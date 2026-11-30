use super::*;

/// mtime-based hot reload, polled from the render loop (throttled).
pub struct ConfigWatcher {
    pub path: PathBuf,
    pub config: AppConfig,
    /// Latest parse errors for the status line.
    pub errors: Vec<String>,
    pub(super) mtime: Option<SystemTime>,
    pub(super) last_check: Instant,
}

impl ConfigWatcher {
    /// Load the file at `path`, or the whole default chain
    /// (`default_paths`, honouring `config-default-files`). The watched
    /// path stays the XDG_CONFIG_HOME file for hot-reload either way.
    pub fn new(path: Option<PathBuf>) -> Self {
        let path = path.unwrap_or_else(default_path);
        let (config, errors) = if path == default_path() {
            AppConfig::load_defaults()
        } else {
            AppConfig::load(&path)
        };
        let mtime = std::fs::metadata(&path).and_then(|m| m.modified()).ok();
        Self {
            path,
            config,
            errors,
            mtime,
            last_check: Instant::now(),
        }
    }

    /// Unconditional re-read (the `reload-config` action path).
    pub fn reload(&mut self) {
        let mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        self.mtime = mtime;
        let (config, errors) = if self.path == default_path() {
            AppConfig::load_defaults()
        } else {
            AppConfig::load(&self.path)
        };
        self.config = config;
        self.errors = errors;
    }

    /// Reparse when the file changed; returns true when `config` changed.
    pub fn poll(&mut self) -> bool {
        if self.last_check.elapsed() < std::time::Duration::from_millis(400) {
            return false;
        }
        self.last_check = Instant::now();
        let mtime = std::fs::metadata(&self.path)
            .and_then(|m| m.modified())
            .ok();
        if mtime == self.mtime {
            return false;
        }
        self.mtime = mtime;
        let (config, errors) = if self.path == default_path() {
            AppConfig::load_defaults()
        } else {
            AppConfig::load(&self.path)
        };
        self.config = config;
        self.errors = errors;
        true
    }
}

/// Insert or replace `key = value` in the config file, preserving every
/// other line (comments, unknown keys). Creates the file and parent dirs
/// when missing — used by the in-app settings page; the watcher then
/// hot-reloads the change like a manual edit.
pub fn upsert_config_key(path: &Path, key: &str, value: &str) {
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut out: Vec<String> = Vec::with_capacity(text.lines().count() + 1);
    let mut done = false;
    for line in text.lines() {
        let k = line
            .split('#')
            .next()
            .unwrap_or("")
            .split('=')
            .next()
            .unwrap_or("")
            .trim();
        if k == key {
            if !done {
                out.push(format!("{key} = {value}"));
                done = true;
            }
        } else {
            out.push(line.to_string());
        }
    }
    if !done {
        out.push(format!("{key} = {value}"));
    }
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, out.join("\n") + "\n");
}
