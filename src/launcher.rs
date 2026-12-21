use smithay_client_toolkit::shell::wlr_layer::LayerSurface;
use tiny_skia::Pixmap;
use std::{cell::OnceCell, collections::HashSet, os::unix::process::CommandExt, process::{Command, Stdio}};

pub struct App {
    pub name: String,
    id: String,
    class: String,
    exec: String,
    icon: String,
    pixmap: OnceCell<Option<Pixmap>>,
}

pub struct Menu {
    pub layer: LayerSurface,
    pub backdrop: LayerSurface,
    pub query: String,
    pub selected: usize,
    pub caret: bool,
    apps: Vec<App>,
}

impl Menu {
    pub fn new(layer: LayerSurface, backdrop: LayerSurface) -> Self {
        Self { layer, backdrop, query: String::new(), selected: 0, caret: true, apps: recent() }
    }

    pub fn matches(&self) -> Vec<&App> {
        let q = self.query.to_lowercase();
        self.apps.iter().filter(|a| a.name.to_lowercase().contains(&q)).collect()
    }
}

impl App {
    pub fn icon(&self, theme: &str, size: u32) -> Option<&Pixmap> {
        self.pixmap.get_or_init(|| crate::icon::load(&self.icon, theme, size)).as_ref()
    }

    pub fn launch(&self) {
        remember(&self.name);
        let child = Command::new("sh")
            .args(["-c", &self.exec])
            .process_group(0)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
        match child {
            Ok(mut c) => drop(std::thread::spawn(move || c.wait())),
            Err(e) => eprintln!("rib: {}: {e}", self.name),
        }
    }
}

fn history_path() -> String {
    let base = std::env::var("XDG_STATE_HOME")
        .unwrap_or_else(|_| format!("{}/.local/state", std::env::var("HOME").unwrap_or_default()));
    format!("{base}/rib/history")
}

fn history() -> Vec<String> {
    let file = std::fs::read_to_string(history_path()).unwrap_or_default();
    file.lines().map(String::from).collect()
}

fn remember(name: &str) {
    let mut names = history();
    names.retain(|n| n != name);
    names.insert(0, name.to_string());
    let path = std::path::PathBuf::from(history_path());
    let saved = path.parent().map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|_| std::fs::write(&path, names.join("\n")));
    if let Err(e) = saved {
        eprintln!("rib: history: {e}");
    }
}

fn recent() -> Vec<App> {
    let mut apps = apps();
    let history = history();
    apps.sort_by_key(|a| history.iter().position(|n| *n == a.name).unwrap_or(usize::MAX));
    apps
}

pub fn app_for(app_id: &str) -> App {
    let same = |s: &str| !app_id.is_empty() && s.eq_ignore_ascii_case(app_id);
    apps().into_iter()
        .find(|a| same(&a.id) || same(&a.class) || same(&a.name) || a.id.rsplit('.').next().is_some_and(same))
        .unwrap_or_else(|| App { name: app_id.into(), id: String::new(), class: String::new(),
                                 exec: String::new(), icon: app_id.into(), pixmap: OnceCell::new() })
}

fn apps() -> Vec<App> {
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| format!("{home}/.local/share"));
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let mut seen = HashSet::new();
    let mut apps = Vec::new();
    for dir in std::iter::once(user.as_str()).chain(system.split(':')) {
        let Ok(files) = std::fs::read_dir(format!("{dir}/applications")) else { continue };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().is_none_or(|e| e != "desktop") || !seen.insert(file.file_name()) {
                continue;
            }
            if let Some(mut app) = std::fs::read_to_string(&path).ok().and_then(|s| parse(&s)) {
                app.id = path.file_stem().unwrap_or_default().to_string_lossy().into_owned();
                apps.push(app);
            }
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

fn parse(file: &str) -> Option<App> {
    let (mut name, mut exec, mut icon, mut main) = (None, None, String::new(), false);
    let mut class = String::new();
    for line in file.lines() {
        if line.starts_with('[') {
            main = line == "[Desktop Entry]";
        } else if main {
            match line.split_once('=') {
                Some(("Name", v)) => name = Some(v.to_string()),
                Some(("Icon", v)) => icon = v.to_string(),
                Some(("StartupWMClass", v)) => class = v.to_string(),
                Some(("Exec", v)) => exec = Some(v.to_string()),
                Some(("NoDisplay" | "Hidden" | "Terminal", "true")) => return None,
                _ => {}
            }
        }
    }
    let exec = exec?.split(' ').filter(|w| !w.starts_with('%')).collect::<Vec<_>>().join(" ");
    Some(App { name: name?, id: String::new(), class, exec, icon, pixmap: OnceCell::new() })
}
