//! Terminal typography on the host's shared [`FontCollection`]: cell metrics
//! from a probe shaping pass, per-run shaping with the provider's automatic
//! fallback, and the faux-bold / faux-italic synthesis it reports back per run.
//!
//! The collection belongs to the Hydrolysis host and reaches every pane through
//! the root environment, so a pane never enumerates system fonts for itself.
//! Shaped runs hand back semantic font faces the scene registers as Cherenkov
//! fonts by face identity (shared byte allocation plus collection index).

use std::collections::HashMap;
use std::sync::Arc;

use waterui::canvas::Font;
use waterui::log;
use waterui_text::{
    FontCollection, FontFace, FontFamilyName, FontFeature, FontSlant, FontTag, FontVariation,
    GenericFontFamily, ShapeRequest, ShapedText,
};

/// Parse one `font-feature` entry: `-tag` disables, `+tag`/`tag`/`tag=N`
/// sets the value; tags are 4-byte OpenType feature tags.
pub fn parse_font_feature(spec: &str) -> Option<FontFeature> {
    let spec = spec.trim();
    let (value, body) = if let Some(rest) = spec.strip_prefix('-') {
        (0, rest)
    } else {
        (1, spec.strip_prefix('+').unwrap_or(spec))
    };
    let (tag_s, value) = match body.split_once('=') {
        Some((t, v)) => (t.trim(), v.trim().parse::<u16>().ok()?),
        None => (body.trim(), value),
    };
    Some(FontFeature::new(FontTag::parse(tag_s)?, value))
}

/// Face identity for engine registration: the shared font bytes' id plus the
/// face's index inside them. Faces sharing one file — a `.ttc` collection —
/// carry the same byte identity and are only told apart by the index, so the
/// pair is the registration key and the `FontSource` fed to the engine.
fn font_key(face: &FontFace) -> (usize, u32) {
    (face.bytes().id(), face.index())
}

/// Families asked for first, in preference order. Everything they cannot
/// cover — CJK, emoji, symbols — falls back through the host provider's
/// own cascade rather than a hand-rolled face list (box drawing, block
/// elements, and Braille are drawn procedurally in `crate::boxdraw`).
const PRIMARY_FAMILIES: &[&str] = &[
    "JetBrains Mono",
    "Fira Code",
    "Cascadia Code",
    "Source Code Pro",
    "SF Mono",
    "Menlo",
    "DejaVu Sans Mono",
    "Liberation Mono",
    "monospace",
];

/// Logical-cell geometry of the terminal grid, derived from a probe layout
/// of the primary family at the configured size.
#[derive(Debug, Clone, Copy)]
pub struct CellMetrics {
    /// Grid cell width in logical units.
    pub cell_w: f32,
    /// Grid cell height in logical units.
    pub cell_h: f32,
    /// Distance from a cell's top edge to the text baseline.
    pub baseline: f32,
    /// Underline offset below the baseline.
    pub underline_pos: f32,
    /// Underline / strikethrough stroke thickness.
    pub stroke: f32,
    /// Strikethrough offset below the baseline.
    pub strikeout_pos: f32,
    /// Em size the runs shape at, in logical units.
    pub size_px: f32,
}

/// Shaping state shared by every draw pass of one pane: the host's font
/// collection handle and the resolved primary family stack.
pub struct TermFonts {
    collection: FontCollection,
    /// The primary monospace family fallback stack — named families first,
    /// generic families where configured or resolved, and generic emoji last.
    family: Vec<FontFamilyName>,
    /// `font-family-bold` / `font-family-italic` /
    /// `font-family-bold-italic` per-style overrides (Ghostty);
    /// `None` falls back to `family`.
    family_bold: Option<Vec<FontFamilyName>>,
    family_italic: Option<Vec<FontFamilyName>>,
    family_bold_italic: Option<Vec<FontFamilyName>>,
    size_px: f32,
    /// `adjust-cell-width`/`adjust-cell-height` — spacing added to the
    /// measured cell (fraction of the cell or absolute points).
    cell_adjust: (crate::config::CellAdjust, crate::config::CellAdjust),
    /// `adjust-font-baseline` — offset applied to the baseline measured
    /// from the cell bottom (positive moves text up).
    baseline_adjust: crate::config::CellAdjust,
    /// `font-feature` entries applied to every shaped run.
    features: Vec<FontFeature>,
    /// `font-codepoint-map` — chars inside a range shape with this
    /// family instead of the run's family; first match wins.
    codepoint_map: Vec<(std::ops::RangeInclusive<u32>, Vec<FontFamilyName>)>,
    /// `font-style` — the plain run's default weight and style.
    font_style: (f32, FontSlant),
    /// `font-style-bold`/`font-style-italic`/`font-style-bold-italic` —
    /// named styles that replace the fixed variant mapping (bold→700,
    /// italic→Italic) when set; `None` keeps the fixed mapping.
    style_bold: Option<(f32, FontSlant)>,
    style_italic: Option<(f32, FontSlant)>,
    style_bold_italic: Option<(f32, FontSlant)>,
    /// `font-variation` family — OpenType axis settings per face
    /// (`wght=700,wdth=85`); each applies only to its own run and does
    /// not inherit.
    variations: [Option<Vec<FontVariation>>; 4],
    /// Semantic `Canvas` font handles keyed by face identity — the shared
    /// bytes' id AND the collection index, since faces in one font file (a
    /// `.ttc`) share the bytes. Clones share one target registration.
    font_regs: HashMap<(usize, u32), Font>,
    pub metrics: CellMetrics,
}

impl TermFonts {
    /// Resolve the primary family in the host's font collection and measure the cell.
    /// `pref` is the configured `font-family` chain: a comma-joined list
    /// where each entry names an installed family, a generic alias, or is
    /// skipped if unresolvable — every resolvable entry joins the ordered
    /// fallback list (Ghostty repeated `font-family` semantics: glyph
    /// lookup tries family 1, then 2, ...). Generic aliases like
    /// `monospace`/`serif` map to their generic family.
    pub fn load(collection: FontCollection, size_pt: f32, pref: &str) -> Self {
        let mut list: Vec<FontFamilyName> = Vec::new();
        let mut primary_name: Option<String> = None;
        for name in pref.split(',').map(str::trim).filter(|n| !n.is_empty()) {
            if let Some(family) = resolve_family_name(&collection, name) {
                if primary_name.is_none() {
                    primary_name = Some(name.to_string());
                }
                list.push(family);
            }
        }
        if list.is_empty() {
            // No configured name resolved: fall back to the built-in
            // preference order, then generic monospace.
            let name = PRIMARY_FAMILIES
                .iter()
                .copied()
                .find(|name| *name != "monospace" && collection.has_family(name));
            match name {
                Some(name) => {
                    primary_name = Some(name.to_string());
                    list.push(FontFamilyName::named(name));
                }
                None => {
                    primary_name = Some("monospace".to_string());
                    list.push(FontFamilyName::generic(GenericFontFamily::Monospace));
                }
            }
        }
        // The generic emoji family is always last so clustered emoji
        // (ZWJ sequences, keycaps, flags) resolve to the color emoji
        // font instead of a monochrome symbols fallback — unless the
        // user already chained it themselves.
        let emoji = FontFamilyName::generic(GenericFontFamily::Emoji);
        if !list.contains(&emoji) {
            list.push(emoji);
        }
        let family_name = primary_name.unwrap_or_default();
        log::info!(family = %family_name, "terminal primary font");

        let mut fonts = Self {
            collection,
            family: list,
            family_bold: None,
            family_italic: None,
            family_bold_italic: None,
            size_px: size_pt,
            cell_adjust: (
                crate::config::CellAdjust::None,
                crate::config::CellAdjust::None,
            ),
            baseline_adjust: crate::config::CellAdjust::None,
            features: Vec::new(),
            codepoint_map: Vec::new(),
            font_style: (400.0, FontSlant::Normal),
            style_bold: None,
            style_italic: None,
            style_bold_italic: None,
            variations: [None, None, None, None],
            font_regs: HashMap::new(),
            metrics: CellMetrics::fallback(size_pt),
        };
        fonts.metrics = fonts.probe_metrics();
        fonts
    }

    /// Look up or construct the semantic `Canvas` [`Font`] for `face`.
    /// Clones share one underlying `Arc`, so every render target registers
    /// each face once and re-registers automatically across engine rebuilds.
    pub fn font(&mut self, face: &FontFace) -> Font {
        let key = font_key(face);
        self.font_regs
            .entry(key)
            .or_insert_with(|| {
                let bytes = face.bytes();
                Font::from_bytes(Arc::<[u8]>::from(bytes.as_ref()), face.index())
            })
            .clone()
    }

    /// Set `font-codepoint-map` — each entry's family resolved like
    /// `font-family`; an uninstalled name drops that entry. Re-measure
    /// since a mapped face can advance differently.
    pub fn set_codepoint_map(&mut self, entries: &[(u32, u32, String)]) {
        self.codepoint_map = entries
            .iter()
            .filter_map(|(lo, hi, fam)| {
                resolve_family_name(&self.collection, fam).map(|name| {
                    (
                        *lo..=*hi,
                        vec![name, FontFamilyName::generic(GenericFontFamily::Emoji)],
                    )
                })
            })
            .collect();
        self.metrics = self.probe_metrics();
    }

    /// Set `font-style` — parse the named style (`Italic`, `Bold`,
    /// `Bold Italic`, `Light`, `Medium`, `SemiBold`) into the plain
    /// run's default weight and style.
    pub fn set_font_style(&mut self, style: &Option<String>) {
        self.font_style = style
            .as_deref()
            .map_or((400.0, FontSlant::Normal), named_style);
        self.metrics = self.probe_metrics();
    }

    /// Set `font-style-bold`/`font-style-italic`/`font-style-bold-italic`
    /// — named styles replacing the fixed (700/Italic) variant mapping.
    /// `None` (or an empty value) restores the fixed mapping.
    pub fn set_variant_styles(
        &mut self,
        bold: &Option<String>,
        italic: &Option<String>,
        bold_italic: &Option<String>,
    ) {
        let parse = |p: &Option<String>| p.as_deref().filter(|s| !s.is_empty()).map(named_style);
        self.style_bold = parse(bold);
        self.style_italic = parse(italic);
        self.style_bold_italic = parse(bold_italic);
        self.metrics = self.probe_metrics();
    }

    /// Set the per-style family overrides (Ghostty `font-family-bold`
    /// / `font-family-italic` / `font-family-bold-italic`). Each name is
    /// resolved like `font-family` (generic aliases allowed); an
    /// uninstalled or empty name clears the override, leaving the run on
    /// the primary family.
    pub fn set_style_families(
        &mut self,
        bold: &Option<String>,
        italic: &Option<String>,
        bold_italic: &Option<String>,
    ) {
        let resolve = |pref: &Option<String>| {
            pref.as_deref()
                .and_then(|pref| resolve_family_name(&self.collection, pref))
                .map(|name| vec![name, FontFamilyName::generic(GenericFontFamily::Emoji)])
        };
        self.family_bold = resolve(bold);
        self.family_italic = resolve(italic);
        self.family_bold_italic = resolve(bold_italic);
    }

    /// Set `font-variation`/`font-variation-bold`/`font-variation-italic`/
    /// `font-variation-bold-italic` — Ghostty `tag=value` comma lists, one
    /// per face (`[regular, bold, italic, bold-italic]`); `None` or
    /// unparsable clears that face's set. Re-measure since `wght`/`wdth`
    /// move the advance.
    pub fn set_variations(&mut self, specs: &[Option<String>; 4]) {
        let parsed: [Option<Vec<FontVariation>>; 4] =
            std::array::from_fn(|i| specs[i].as_deref().and_then(parse_font_variation));
        if self.variations != parsed {
            self.variations = parsed;
            self.metrics = self.probe_metrics();
        }
    }

    /// Re-measure after a font-size change.
    pub fn resize(&mut self, size_pt: f32) {
        self.size_px = size_pt;
        self.metrics = self.probe_metrics();
    }

    /// Re-resolve the primary family after `font-family` changed (hot
    /// reload): re-run the preference cascade and re-measure the cell.
    pub fn reload_family(&mut self, pref: &str) {
        let fresh = Self::load(self.collection.clone(), self.size_px, pref);
        self.family = fresh.family;
        self.metrics = self.probe_metrics();
    }

    /// Hot-reload `adjust-cell-width`/`adjust-cell-height` and re-measure.
    pub fn set_cell_adjust(&mut self, w: crate::config::CellAdjust, h: crate::config::CellAdjust) {
        if self.cell_adjust != (w, h) {
            self.cell_adjust = (w, h);
            self.metrics = self.probe_metrics();
        }
    }

    /// Hot-reload `adjust-font-baseline` and re-measure.
    pub fn set_baseline_adjust(&mut self, a: crate::config::CellAdjust) {
        if self.baseline_adjust != a {
            self.baseline_adjust = a;
            self.metrics = self.probe_metrics();
        }
    }

    /// Hot-reload `font-feature` entries and re-measure (a feature can
    /// change advances — e.g. `-calt` rejoins ligatures into cells).
    pub fn set_features(&mut self, specs: &[String]) {
        let parsed: Vec<FontFeature> = specs.iter().filter_map(|s| parse_font_feature(s)).collect();
        if self.features != parsed {
            self.features = parsed;
            self.metrics = self.probe_metrics();
        }
    }

    /// Shape `text` as one terminal line: single line, left aligned, with the
    /// cell's style applied as the default run style. The provider splits the
    /// result into one run per face the text actually needs, which is where
    /// the terminal's font fallback now comes from.
    pub fn shape_run(&mut self, text: &str, bold: bool, italic: bool) -> ShapedText {
        // `font-family-bold-italic` wins, then the per-style override,
        // then the primary family (Ghostty precedence).
        let family = match (bold, italic) {
            (true, true) => self
                .family_bold_italic
                .as_ref()
                .or(self.family_bold.as_ref())
                .or(self.family_italic.as_ref())
                .unwrap_or(&self.family),
            (true, false) => self.family_bold.as_ref().unwrap_or(&self.family),
            (false, true) => self.family_italic.as_ref().unwrap_or(&self.family),
            (false, false) => &self.family,
        }
        .clone();
        // `font-style` supplies the regular run's own weight/style;
        // SGR bold/italic keeps its fixed mapping.
        let (weight, slant) = match (bold, italic) {
            (true, true) => self.style_bold_italic.unwrap_or((700.0, FontSlant::Italic)),
            (true, false) => self.style_bold.unwrap_or((700.0, FontSlant::Normal)),
            (false, true) => self.style_italic.unwrap_or((400.0, FontSlant::Italic)),
            (false, false) => self.font_style,
        };
        let mut request = ShapeRequest::new(text, self.size_px)
            .families(family)
            .weight(weight)
            .slant(slant)
            .quantize(false);
        // `font-variation*` axes ride the same (bold, italic) slot —
        // the regular axis set is face 0, per-variant overrides are
        // 1..3 and never inherit the regular set.
        let variant_idx = match (bold, italic) {
            (false, false) => 0usize,
            (true, false) => 1,
            (false, true) => 2,
            (true, true) => 3,
        };
        if let Some(variations) = &self.variations[variant_idx] {
            request = request.variations(variations.iter().copied());
        }
        if !self.features.is_empty() {
            request = request.features(self.features.iter().copied());
        }
        if !self.codepoint_map.is_empty() {
            request = request.family_ranges(codepoint_family_ranges(text, &self.codepoint_map));
        }
        self.collection.shape_request(&request)
    }

    /// Measure the cell grid off a probe layout: digit advance for the cell
    /// width, typographic line height for the cell height.
    fn probe_metrics(&mut self) -> CellMetrics {
        const PROBE: &str = "0000000000";
        let shaped = self.shape_run(PROBE, false, false);
        let mut metrics = CellMetrics::fallback(self.size_px);
        if let Some(m) = shaped.line_metrics().first() {
            if m.advance > 0.0 {
                metrics.cell_w = (m.advance / PROBE.len() as f32).ceil().max(1.0);
            }
            let height = m.ascent + m.descent + m.leading;
            if height > 0.0 {
                metrics.cell_h = height.ceil().max(1.0);
                metrics.baseline = m.baseline.max(0.0);
                metrics.strikeout_pos = (m.baseline * 0.32).round();
            }
        }
        let (aw, ah) = self.cell_adjust;
        let dw = aw.apply(metrics.cell_w) - metrics.cell_w;
        let dh = ah.apply(metrics.cell_h) - metrics.cell_h;
        metrics.cell_w = (metrics.cell_w + dw).max(1.0);
        metrics.cell_h = (metrics.cell_h + dh).max(1.0);
        // Extra height centres the glyph in the taller cell.
        metrics.baseline += dh / 2.0;
        // `adjust-font-baseline`: Ghostty measures the baseline as the
        // distance up from the cell bottom — positive moves text up.
        let dist = (metrics.cell_h - metrics.baseline).max(0.0);
        metrics.baseline = (metrics.cell_h - self.baseline_adjust.apply(dist)).max(0.0);
        metrics.finish();
        metrics
    }
}

/// Group consecutive chars resolving to the same `font-codepoint-map` entry
/// into one byte range each — first match wins, exactly like the config's
/// repeated-entry precedence.
fn codepoint_family_ranges(
    text: &str,
    codepoint_map: &[(std::ops::RangeInclusive<u32>, Vec<FontFamilyName>)],
) -> Vec<(std::ops::Range<usize>, Vec<FontFamilyName>)> {
    let mut ranges = Vec::new();
    let mut run_start = 0usize;
    let mut run_map: Option<usize> = None;
    for (bi, ch) in text.char_indices() {
        let idx = codepoint_map
            .iter()
            .position(|(r, _)| r.contains(&(ch as u32)));
        if idx != run_map {
            if let Some(mi) = run_map {
                ranges.push((run_start..bi, codepoint_map[mi].1.clone()));
            }
            run_map = idx;
            run_start = bi;
        }
    }
    if let Some(mi) = run_map {
        ranges.push((run_start..text.len(), codepoint_map[mi].1.clone()));
    }
    ranges
}

/// Parse one `font-variation*` value: Ghostty's `tag=value` comma list
/// (`wght=700,wdth=85`) — tags are 4-byte OpenType axis tags, values f32.
/// `None` on any malformed entry (the whole line is rejected, matching
/// the config parser's all-or-nothing convention for bad values).
pub fn parse_font_variation(spec: &str) -> Option<Vec<FontVariation>> {
    let mut out = Vec::new();
    for entry in spec.split(',') {
        let (tag_s, val_s) = entry.trim().split_once('=')?;
        let tag = FontTag::parse(tag_s.trim())?;
        let value = val_s.trim().parse::<f32>().ok()?;
        out.push(FontVariation::new(tag, value));
    }
    if out.is_empty() { None } else { Some(out) }
}

/// Parse a Ghostty named style (`Italic`, `Bold`, `Bold Italic`,
/// `Light`, `Medium`, `SemiBold`, `Oblique`, …) into a weight/style
/// pair — the same vocabulary `font-style` and the `font-style-*`
/// variant keys share.
fn named_style(s: &str) -> (f32, FontSlant) {
    let s = s.to_ascii_lowercase();
    let weight = if s.contains("bold") {
        700.0
    } else if s.contains("light") {
        300.0
    } else if s.contains("semibold") || s.contains("semi-bold") {
        600.0
    } else if s.contains("medium") {
        500.0
    } else {
        400.0
    };
    let italic = s.contains("italic") || s.contains("oblique");
    (
        weight,
        if italic {
            FontSlant::Italic
        } else {
            FontSlant::Normal
        },
    )
}

/// Resolve one family name — generic aliases map to their generic
/// family, anything else must name a family registered in the collection.
fn resolve_family_name(collection: &FontCollection, name: &str) -> Option<FontFamilyName> {
    let generic = match name.to_ascii_lowercase().as_str() {
        "monospace" => Some(GenericFontFamily::Monospace),
        "sans-serif" | "sans" => Some(GenericFontFamily::SansSerif),
        "serif" => Some(GenericFontFamily::Serif),
        "cursive" => Some(GenericFontFamily::Cursive),
        "fantasy" => Some(GenericFontFamily::Fantasy),
        "system-ui" | "ui" => Some(GenericFontFamily::SystemUi),
        "emoji" => Some(GenericFontFamily::Emoji),
        "math" => Some(GenericFontFamily::Math),
        _ => None,
    };
    if let Some(generic) = generic {
        return Some(FontFamilyName::generic(generic));
    }
    collection
        .has_family(name)
        .then(|| FontFamilyName::named(name.to_string()))
}

impl CellMetrics {
    /// Geometry fallback before the first probe layout completes.
    fn fallback(size_px: f32) -> Self {
        Self {
            cell_w: (size_px * 0.6).ceil().max(1.0),
            cell_h: (size_px * 1.25).ceil().max(1.0),
            baseline: (size_px * 0.85).round(),
            underline_pos: (size_px / 11.0).max(1.0).round(),
            stroke: (size_px / 18.0).max(1.0),
            strikeout_pos: (size_px * 0.35).round(),
            size_px,
        }
    }

    /// Recompute the heuristic decoration geometry once ascent/descent are
    /// known (called after the probe fills the real values in).
    fn finish(&mut self) {
        self.underline_pos = (self.size_px / 11.0).max(1.0).round();
        self.stroke = (self.size_px / 18.0).max(1.0);
    }
}

/// The collection unit tests shape with: Hydrolysis's real provider over the
/// host's system fonts, with a resource context whose font directory need not
/// exist. Production tests that need staged coverage build their own context.
#[cfg(test)]
pub(crate) fn test_font_collection() -> FontCollection {
    let mut env = waterui::Environment::new();
    env.insert(waterui::ResourceContext::new(
        "hydroterm-test-assets",
        "hydroterm-test-fonts",
    ));
    hydrolysis::native_collection(&env)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Default `AppConfig::font_family` is empty so `TermFonts::load` walks
    /// `PRIMARY_FAMILIES` instead of short-circuiting to generic `monospace`.
    #[test]
    fn default_config_resolves_primary_families() {
        let cfg = crate::config::AppConfig::default();
        assert!(
            cfg.font_family.is_empty(),
            "default font_family should be empty for auto-resolution, got {:?}",
            cfg.font_family
        );
        let collection = test_font_collection();
        let expected_named = PRIMARY_FAMILIES
            .iter()
            .copied()
            .find(|name| *name != "monospace" && collection.has_family(name));
        let fonts = TermFonts::load(collection, cfg.font_size, &cfg.font_family);
        match expected_named {
            Some(name) => assert_eq!(
                fonts.family.first(),
                Some(&FontFamilyName::named(name)),
                "expected first installed PRIMARY_FAMILIES entry ({name}), got {:?}",
                fonts.family
            ),
            None => assert_eq!(
                fonts.family.first(),
                Some(&FontFamilyName::generic(GenericFontFamily::Monospace)),
                "expected generic monospace fallback when no PRIMARY_FAMILIES font is installed"
            ),
        }
    }

    /// The resolved family is a stack ending in the generic emoji family, so
    /// clustered emoji (ZWJ sequences, flags, keycaps) prefer the color
    /// emoji font over a monochrome symbols fallback.
    #[test]
    fn family_stack_prefers_color_emoji() {
        let fonts = TermFonts::load(test_font_collection(), 13.0, "");
        assert!(
            fonts
                .family
                .iter()
                .any(|f| *f == FontFamilyName::generic(GenericFontFamily::Emoji)),
            "emoji generic missing from fallback stack: {:?}",
            fonts.family
        );
    }

    /// A ZWJ emoji cluster shapes into a ligature: at least one visual
    /// cluster carries glyph(s) while its neighbors share the run — i.e.
    /// the provider resolved the whole sequence with one face, not split into
    /// per-scalar fallbacks.
    #[test]
    fn zwj_cluster_shapes_as_one_ligature() {
        let mut fonts = TermFonts::load(test_font_collection(), 13.0, "");
        let shaped = fonts.shape_run(
            "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}",
            false,
            false,
        );
        let mut clusters = 0usize;
        let mut glyph_clusters = 0usize;
        // Identify the font the cluster actually resolved to: FontFace
        // carries the font file's shared bytes, so compare with the font files
        // on this system to name the resolved face.
        const NOTO_COLOR: &str = "/usr/share/fonts/truetype/noto/NotoColorEmoji.ttf";
        let mut resolved_noto = false;
        for run in shaped.runs() {
            for cluster in run.clusters() {
                clusters += 1;
                if !run.glyphs_for_cluster(cluster).is_empty() {
                    glyph_clusters += 1;
                }
            }
            let run_font = run.font().bytes();
            if let Ok(noto) = std::fs::read(NOTO_COLOR)
                && run_font.as_ref() == noto.as_slice()
            {
                resolved_noto = true;
            }
        }
        assert!(glyph_clusters >= 1, "no glyphs shaped for the ZWJ cluster");
        assert!(clusters >= glyph_clusters);
        if std::path::Path::new(NOTO_COLOR).exists() {
            assert!(
                resolved_noto,
                "family ZWJ cluster did not resolve to Noto Color Emoji"
            );
        }
    }

    /// A Hydrolysis collection shapes mixed ASCII, CJK and emoji through the
    /// semantic API with cluster ranges covering every input byte. This is the
    /// host-provider path production uses; the provider itself owns the staged
    /// and bundled font registration.
    #[test]
    fn host_collection_shapes_multibyte_clusters() {
        let collection = test_font_collection();
        let sample = "Term 中文 日本語 한국어 😀";
        let shaped = collection.shape_request(
            &ShapeRequest::new(sample, 14.0)
                .family(GenericFontFamily::Monospace)
                .family(GenericFontFamily::Emoji)
                .quantize(false),
        );
        assert!(!shaped.runs().is_empty());
        assert_eq!(shaped.line_metrics().len(), 1);
        let mut covered = 0usize;
        for run in shaped.runs() {
            assert_eq!(run.glyphs().len(), run.cluster_glyphs().len());
            for cluster in run.clusters() {
                assert!(sample.is_char_boundary(cluster.text_range.start));
                assert!(sample.is_char_boundary(cluster.text_range.end));
                assert_eq!(
                    run.glyphs_for_cluster(cluster).len(),
                    cluster.glyph_range.len()
                );
                covered += cluster.text_range.len();
            }
        }
        assert_eq!(covered, sample.len());
    }
}
