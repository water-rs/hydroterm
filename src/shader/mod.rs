//! Custom post-processing shaders (`custom-shader` / `custom-shader-animation`,
//! issues `#53` and `#54`).
//!
//! Supports both native WaterUI `ShaderEffect` `.wgsl` modules and
//! Shadertoy/Ghostty-compatible `.glsl` shaders (`mainImage(out vec4, in vec2)`
//! with `iResolution`, `iTime`, `iTimeDelta`, `iFrameRate`, `iFrame`,
//! `iChannel0`, `iMouse`, `iDate`, `iCurrentCursor`, `iPreviousCursor`,
//! `iCurrentCursorColor`, `iPreviousCursorColor`, `iTimeCursorChange`, and
//! `iFocus`).

use std::path::Path;
use std::time::Instant;

use alacritty_terminal::vte::ansi::Rgb;
use waterui::AnyView;
use waterui::View;
use waterui::graphics::backend::filtrate::{SHADER_EFFECT_MAX_PARAMS, ShaderEffect};
use waterui::layout::Rect as UiRect;
use waterui::log;
use waterui::prelude::*;
use waterui::reactive::{Binding, Computed, binding};

use crate::config::CustomShaderAnimation;

/// Total `f32` uniform slots wired onto each `ShaderEffect`.
pub const SHADER_PARAM_SLOTS: usize = SHADER_EFFECT_MAX_PARAMS;

type CursorSnapshot = ([f32; 4], Rgb);

/// Live terminal state mirrored into the 16 `f32` reactive parameters of
/// every mounted custom shader on a `Session`.
#[derive(Clone)]
pub struct SessionShaderParams {
    slots: [Binding<f32>; SHADER_PARAM_SLOTS],
    pub focused: Binding<bool>,
    epoch: Instant,
    last_cursor: std::rc::Rc<std::cell::Cell<Option<CursorSnapshot>>>,
}

impl SessionShaderParams {
    pub fn new(boot_epoch: Instant) -> Self {
        let slots = std::array::from_fn(|_| binding(0.0_f32));
        let params = Self {
            slots,
            focused: binding(false),
            epoch: boot_epoch,
            last_cursor: std::rc::Rc::new(std::cell::Cell::new(None)),
        };
        params.refresh_date(false);
        params
    }

    pub fn slot(&self, index: usize) -> Binding<f32> {
        self.slots[index].clone()
    }

    fn set_slot(&self, index: usize, value: f32) {
        if (self.slots[index].snapshot() - value).abs() > 1e-6 {
            self.slots[index].set(value);
        }
    }

    /// Refresh `iDate` (`ymd` + `iFocus` in slot 14, midnight-relative seconds
    /// base in slot 15 so `slot[15] + uniforms.time` tracks wall-clock seconds
    /// smoothly across frames).
    pub fn refresh_date(&self, focused: bool) {
        let now = jiff::Zoned::now();
        let year = u32::try_from(now.year().clamp(0, 9999)).unwrap_or(0);
        let month_zero = u32::try_from((now.month() - 1).clamp(0, 11)).unwrap_or(0);
        let day = u32::try_from(now.day().clamp(1, 31)).unwrap_or(1);
        let ymd_focus = ((year * 16 + month_zero) * 32 + day) * 2 + u32::from(focused);
        let secs_today = f32::from(now.hour()) * 3600.0
            + f32::from(now.minute()) * 60.0
            + f32::from(now.second())
            + now.subsec_nanosecond() as f32 * 1e-9;
        let elapsed = self.epoch.elapsed().as_secs_f32();
        self.set_slot(14, ymd_focus as f32);
        self.set_slot(15, secs_today - elapsed);
    }

    pub fn set_focused(&self, focused: bool) {
        if self.focused.snapshot() != focused {
            self.focused.set(focused);
        }
        self.refresh_date(focused);
    }

    /// Update `iMouse.xy` on pointer motion (normalized `[0..1]` in bottom-left
    /// Shadertoy space so physical-pixel scaling in the shader is exact at any
    /// HiDPI scale factor).
    pub fn note_mouse_move(&self, x: f32, y: f32, pane_w: f32, pane_h: f32) {
        if pane_w <= 0.0 || pane_h <= 0.0 {
            return;
        }
        let nx = (x / pane_w).clamp(0.0, 1.0);
        let ny = (1.0 - y / pane_h).clamp(0.0, 1.0);
        self.set_slot(0, nx);
        self.set_slot(1, ny);
    }

    /// Update `iMouse` on button press/release (Shadertoy convention: `zw > 0`
    /// while held, `zw < 0` after release).
    pub fn note_mouse_button(&self, x: f32, y: f32, pressed: bool, pane_w: f32, pane_h: f32) {
        if pane_w <= 0.0 || pane_h <= 0.0 {
            return;
        }
        let nx = (x / pane_w).clamp(0.0, 1.0);
        let ny = (1.0 - y / pane_h).clamp(0.0, 1.0);
        self.set_slot(0, nx);
        self.set_slot(1, ny);
        if pressed {
            self.set_slot(2, nx.max(1e-5));
            self.set_slot(3, ny.max(1e-5));
        } else {
            let cx = self.slots[2].snapshot().abs();
            let cy = self.slots[3].snapshot().abs();
            self.set_slot(2, -cx.max(1e-5));
            self.set_slot(3, -cy.max(1e-5));
        }
    }

    /// Update `iCurrentCursor`, `iPreviousCursor`, their colors, and
    /// `iTimeCursorChange` when the cursor geometry changes.
    pub fn note_cursor(&self, cursor: Option<(UiRect, Rgb)>, pane_w: f32, pane_h: f32) {
        if pane_w <= 0.0 || pane_h <= 0.0 {
            return;
        }
        let Some((rect, color)) = cursor else {
            return;
        };
        let cur_norm = [
            (rect.x() / pane_w).clamp(0.0, 1.0),
            (1.0 - rect.y() / pane_h).clamp(0.0, 1.0),
            (rect.width() / pane_w).clamp(0.0, 1.0),
            (rect.height() / pane_h).clamp(0.0, 1.0),
        ];
        let prev = self.last_cursor.get();
        let geometry_changed = prev.is_none_or(|(p, _)| {
            (p[0] - cur_norm[0]).abs() > 1e-4
                || (p[1] - cur_norm[1]).abs() > 1e-4
                || (p[2] - cur_norm[2]).abs() > 1e-4
                || (p[3] - cur_norm[3]).abs() > 1e-4
        });
        if geometry_changed {
            let (prev_norm, prev_rgb) = prev.unwrap_or((cur_norm, color));
            self.set_slot(8, prev_norm[0]);
            self.set_slot(9, prev_norm[1]);
            self.set_slot(10, pack_norm_pair(prev_norm[2], prev_norm[3]));
            self.set_slot(12, pack_rgb(prev_rgb));
            self.set_slot(13, self.epoch.elapsed().as_secs_f32());
            self.last_cursor.set(Some((cur_norm, color)));
            self.refresh_date(self.focused.snapshot());
        } else if prev.is_some_and(|(_, c)| c != color) {
            self.last_cursor.set(Some((cur_norm, color)));
        }
        self.set_slot(4, cur_norm[0]);
        self.set_slot(5, cur_norm[1]);
        self.set_slot(6, cur_norm[2]);
        self.set_slot(7, cur_norm[3]);
        self.set_slot(11, pack_rgb(color));
    }
}

fn pack_rgb(rgb: Rgb) -> f32 {
    let packed = (u32::from(rgb.r) << 16) | (u32::from(rgb.g) << 8) | u32::from(rgb.b);
    packed as f32
}

fn pack_norm_pair(w: f32, h: f32) -> f32 {
    let qw = (w.clamp(0.0, 1.0) * 4095.0).round() as u32;
    let qh = (h.clamp(0.0, 1.0) * 4095.0).round() as u32;
    (qw * 4096 + qh) as f32
}

const GLSL_WRAPPER_PREFIX: &str = include_str!("glsl_prefix.glsl");
const GLSL_WRAPPER_SUFFIX: &str = include_str!("glsl_suffix.glsl");

/// Translate a Shadertoy / Ghostty GLSL fragment shader (`mainImage`) into a
/// validated WGSL module compatible with WaterUI's [`ShaderEffect`].
pub fn glsl_to_wgsl(user_glsl: &str) -> Result<String, String> {
    // Strip any leading `#version` directive from user GLSL so our `#version 450`
    // header stays on line 1 while preserving line numbers via a blank line.
    let sanitized: String = user_glsl
        .lines()
        .map(|line| {
            if line.trim_start().starts_with("#version") {
                ""
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join("\n");

    let prefix_lines = GLSL_WRAPPER_PREFIX.lines().count();
    let full_glsl = format!("{GLSL_WRAPPER_PREFIX}\n{sanitized}\n{GLSL_WRAPPER_SUFFIX}");

    let mut frontend = naga::front::glsl::Frontend::default();
    let options = naga::front::glsl::Options::from(naga::ShaderStage::Fragment);
    let module = frontend.parse(&options, &full_glsl).map_err(|errors| {
        errors
            .errors
            .iter()
            .map(|err| format_glsl_error(err, &full_glsl, prefix_lines))
            .collect::<Vec<_>>()
            .join("\n")
    })?;

    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::default(),
    )
    .validate(&module)
    .map_err(|err| err.emit_to_string(&full_glsl))?;

    let raw_wgsl =
        naga::back::wgsl::write_string(&module, &info, naga::back::wgsl::WriterFlags::empty())
            .map_err(|err| err.to_string())?;

    adapt_naga_wgsl_to_shader_effect(&raw_wgsl)
}

fn format_glsl_error(
    err: &naga::front::glsl::Error,
    full_source: &str,
    prefix_lines: usize,
) -> String {
    if let Some(loc) = err.location(full_source) {
        let user_line = (loc.line_number as usize).saturating_sub(prefix_lines);
        if user_line > 0 {
            return format!("line {user_line}:{}: {}", loc.line_position, err.kind);
        }
    }
    format!("{}", err.kind)
}

/// Rewrite the WGSL emitted by `naga::back::wgsl` for the GLSL wrapper so it
/// binds directly against `ShaderEffect`'s prelude (`input_texture`,
/// `input_sampler`, `uniforms`, and `@fragment fn main(in: VertexOutput)`).
fn adapt_naga_wgsl_to_shader_effect(raw: &str) -> Result<String, String> {
    // Remove the temporary uniform struct & `@group(0) @binding(0..2)` lines and
    // naga's `@fragment fn main(...)` tail, keeping all translated types,
    // globals, user functions, and `fn main_1()` body, then wire our own
    // `@fragment fn main(in: VertexOutput) -> @location(0) vec4<f32>`.
    let mut out = String::with_capacity(raw.len() + 256);
    let mut lines = raw.lines().peekable();
    while let Some(line) = lines.next() {
        let trimmed = line.trim();
        if trimmed.starts_with("struct _HtEffectUniforms ")
            || trimmed.starts_with("struct FragmentOutput ")
        {
            for next in lines.by_ref() {
                if next.trim() == "}" {
                    break;
                }
            }
            continue;
        }
        if trimmed.starts_with("@group(0) @binding(") {
            // Naga may emit `@group(0) @binding(N)` on its own line before `var`
            // or inline with `var`.
            if !trimmed.contains(';') {
                let _ = lines.next();
            }
            continue;
        }
        if trimmed == "@fragment" {
            // Skip `@fragment fn main(...) { ... }` to the matching `}` at col 0.
            for next in lines.by_ref() {
                if next == "}" {
                    break;
                }
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
    }

    let rewritten = out
        .replace("_ht_input_tex", "input_texture")
        .replace("_ht_input_samp", "input_sampler")
        .replace("_ht_u", "uniforms");

    let frag_coord_assign = rewritten
        .lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("var<private> ")?;
            let ident = rest.split(':').next()?.trim();
            ident
                .starts_with("gl_FragCoord")
                .then(|| format!("    {ident} = in.position;\n"))
        })
        .unwrap_or_default();
    let frag_out_ident = rewritten
        .lines()
        .find_map(|line| {
            let rest = line.trim().strip_prefix("var<private> ")?;
            let ident = rest.split(':').next()?.trim();
            ident.starts_with("_ht_frag_out").then(|| ident.to_string())
        })
        .ok_or_else(|| "translated GLSL missing _ht_frag_out output global".to_string())?;

    let final_wgsl = format!(
        "{rewritten}\n\
         @fragment\n\
         fn main(in: VertexOutput) -> @location(0) vec4<f32> {{\n\
         {frag_coord_assign}\
             main_1();\n\
             return {frag_out_ident};\n\
         }}\n"
    );

    // Validate against `ShaderEffect::new` immediately so any mismatch is
    // caught at compile time with naga's diagnostic.
    ShaderEffect::new(&final_wgsl).map_err(|e| e.to_string())?;
    Ok(final_wgsl)
}

/// Compile one `custom-shader` path (`.wgsl` or Shadertoy/Ghostty GLSL) into
/// a validated [`ShaderEffect`].
pub fn compile_shader_path(path: &Path, config_dir: Option<&Path>) -> Result<ShaderEffect, String> {
    let resolved = if path.is_relative()
        && let Some(dir) = config_dir
    {
        dir.join(path)
    } else {
        path.to_path_buf()
    };
    let source = std::fs::read_to_string(&resolved)
        .map_err(|err| format!("cannot read {}: {err}", resolved.display()))?;
    let is_wgsl = resolved
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wgsl"));
    if is_wgsl {
        ShaderEffect::new(&source).map_err(|err| format!("{}: {err}", resolved.display()))
    } else {
        let wgsl = glsl_to_wgsl(&source).map_err(|err| format!("{}: {err}", resolved.display()))?;
        ShaderEffect::new(&wgsl).map_err(|err| format!("{}: {err}", resolved.display()))
    }
}

/// Wrap `view` with every valid `custom-shader` in order, wiring all 16
/// reactive uniform slots and `custom-shader-animation`. Invalid shaders log a
/// `hydroterm config:` error and are skipped without blanking the pane.
pub fn wrap_with_custom_shaders<V: View + 'static>(
    view: V,
    paths: &[std::path::PathBuf],
    config_dir: Option<&Path>,
    anim_mode: CustomShaderAnimation,
    params: &SessionShaderParams,
) -> AnyView {
    if paths.is_empty() {
        return AnyView::new(view);
    }
    let continuous: Computed<bool> = match anim_mode {
        CustomShaderAnimation::False => Computed::constant(false),
        CustomShaderAnimation::Always => Computed::constant(true),
        CustomShaderAnimation::Focused => params.focused.clone().computed(),
    };
    let mut current = AnyView::new(view);
    for path in paths {
        match compile_shader_path(path, config_dir) {
            Ok(effect) => {
                let mut with_effect = waterui::graphics::WithEffect::new(current, effect);
                for idx in 0..SHADER_PARAM_SLOTS {
                    with_effect = with_effect.param(params.slot(idx));
                }
                current = AnyView::new(with_effect.continuous(continuous.clone()));
            }
            Err(err) => {
                log::error!("hydroterm config: custom-shader {err}");
            }
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn glsl_crt_scanline_shader_translates_and_validates() {
        let crt_glsl = r"
            void mainImage(out vec4 fragColor, in vec2 fragCoord) {
                vec2 uv = fragCoord / iResolution.xy;
                vec4 base = texture(iChannel0, uv);
                float scan = 0.85 + 0.15 * sin(fragCoord.y * 3.14159 + iTime * 4.0);
                fragColor = vec4(base.rgb * scan, base.a);
            }
        ";
        let wgsl = glsl_to_wgsl(crt_glsl).expect("CRT GLSL should compile to valid WGSL");
        ShaderEffect::new(&wgsl).expect("translated WGSL should validate in ShaderEffect");
    }

    #[test]
    fn glsl_cursor_trail_shader_reads_mouse_date_and_cursor_uniforms() {
        let trail_glsl = r"
            const float DURATION = 0.25;
            void mainImage(out vec4 fragColor, in vec2 fragCoord) {
                vec2 uv = fragCoord / iResolution.xy;
                vec4 terminal = texture(iChannel0, uv);
                vec2 curCenter = iCurrentCursor.xy + vec2(iCurrentCursor.z * 0.5, -iCurrentCursor.w * 0.5);
                vec2 prevCenter = iPreviousCursor.xy + vec2(iPreviousCursor.z * 0.5, -iPreviousCursor.w * 0.5);
                float t = clamp((iTime - iTimeCursorChange) / DURATION, 0.0, 1.0);
                vec2 trailPos = mix(prevCenter, curCenter, t);
                float dist = length(fragCoord - trailPos);
                float glow = smoothstep(40.0, 0.0, dist) * (1.0 - t);
                float mouseGlow = smoothstep(30.0, 0.0, length(fragCoord - iMouse.xy)) * 0.2;
                float datePulse = fract(iDate.w * 0.01) * 0.01 + float(iFrame % 2) * 0.0;
                vec4 trailCol = mix(iPreviousCursorColor, iCurrentCursorColor, t);
                fragColor = vec4(terminal.rgb + trailCol.rgb * (glow + mouseGlow + datePulse) * iFocus, terminal.a);
            }
        ";
        let wgsl =
            glsl_to_wgsl(trail_glsl).expect("cursor-trail GLSL should compile to valid WGSL");
        ShaderEffect::new(&wgsl).expect("translated cursor-trail WGSL should validate");
    }

    #[test]
    fn malformed_glsl_reports_user_line_number() {
        let broken = "void mainImage(out vec4 fragColor, in vec2 fragCoord) {\n    fragColor = unknownSymbol;\n}\n";
        let err = glsl_to_wgsl(broken).expect_err("broken GLSL must fail");
        assert!(
            err.contains("line 2:") || err.contains("unknownSymbol"),
            "diagnostic should name user line or symbol, got: {err}"
        );
    }

    #[test]
    fn offscreen_glsl_shader_renders_and_updates_reactive_uniforms() {
        std::thread::spawn(|| {
            let shader_path = std::env::temp_dir().join(format!(
                "hydroterm-shader-offscreen-{}.glsl",
                std::process::id()
            ));
            // Swaps B -> R and encodes normalized `iMouse.x / iResolution.x` into G
            // when `iFocus > 0.5`.
            let glsl = r"
                void mainImage(out vec4 fragColor, in vec2 fragCoord) {
                    vec2 uv = fragCoord / iResolution.xy;
                    vec4 src = texture(iChannel0, uv);
                    float mx = clamp(iMouse.x / max(iResolution.x, 1.0), 0.0, 1.0) * iFocus;
                    fragColor = vec4(src.b, mx, src.r, 1.0);
                }
            ";
            std::fs::write(&shader_path, glsl).expect("write temporary GLSL shader");

            let params = SessionShaderParams::new(Instant::now());
            params.set_focused(true);
            params.note_mouse_move(0.0, 0.0, 64.0, 64.0);

            let paths = vec![shader_path.clone()];
            let params_for_view = params.clone();
            let paths_for_view = paths.clone();
            let runtime = hydrolysis::HeadlessRuntime::new(
                waterui::Environment::new(),
                move || {
                    let base = waterui::Color::srgb(0, 0, 255).width(64.0).height(64.0);
                    wrap_with_custom_shaders(
                        base,
                        &paths_for_view,
                        None,
                        CustomShaderAnimation::Always,
                        &params_for_view,
                    )
                },
                64,
                64,
                hydrolysis_m3::Material3::defaults(),
                hydrolysis::FontFamilyResolution::Lenient,
            );
            let mut runtime = match runtime {
                Ok(rt) => rt,
                Err(unavailable) => {
                    let _ = std::fs::remove_file(&shader_path);
                    panic!("offscreen GPU painter required on this host: {unavailable}");
                }
            };

            let snap1 = runtime
                .pump_snapshot()
                .into_snapshot()
                .expect("first offscreen snapshot");
            let mid = ((32 * 64 + 32) * 4) as usize;
            let px1 = &snap1.rgba8()[mid..mid + 4];
            assert!(
                px1[0] > 200 && px1[1] < 20 && px1[2] < 30,
                "expected shader to swap blue source into red channel with G≈0, got RGBA={px1:?}"
            );

            // Move pointer to x=64 (right edge) -> reactive `iMouse.x` uniform updates G to ~255
            // without rebuilding the view!
            params.note_mouse_move(64.0, 32.0, 64.0, 64.0);
            runtime.request_redraw();
            let snap2 = runtime
                .pump_snapshot()
                .into_snapshot()
                .expect("second offscreen snapshot after iMouse update");
            let px2 = &snap2.rgba8()[mid..mid + 4];
            assert!(
                px2[0] > 200 && px2[1] > 180 && px2[2] < 30,
                "expected reactive iMouse.x uniform update to raise green channel, got RGBA={px2:?}"
            );

            let _ = std::fs::remove_file(&shader_path);
        })
        .join()
        .expect("offscreen shader test thread panicked");
    }
}
