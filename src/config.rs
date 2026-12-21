macro_rules! config {
    ($($f:ident: $t:ty),*) => {
        #[derive(Default)]
        pub struct Config { $(pub $f: $t),* }

        impl Config {
            fn set(&mut self, key: &str, value: &str) -> Result<(), String> {
                match key {
                    $(stringify!($f) => self.$f = <$t>::parse_value(value)
                        .ok_or_else(|| format!("bad value for {key}: {value}"))?,)*
                    _ => return Err(format!("unknown key {key}")),
                }
                Ok(())
            }
        }
    };
}
config!(position: String, height: u32, padding: f32, gap: f32, background: String,
    foreground: String, font: String, font_size: f32, clock_format: String,
    tooltip_format: String, launcher_icon: String,
    left: Vec<String>, center: Vec<String>, right: Vec<String>,
    launcher_width: u32, launcher_rows: usize, launcher_row_height: u32, launcher_radius: f32,
    launcher_selected: String,
    launcher_icon_size: u32, launcher_icon_theme: String,
    dock_icon_size: u32, dock_gap: f32, dock_enabled: bool, launcher_enabled: bool, clock_enabled: bool,
    launcher_size: f32, launcher_color: String, hover: String, hover_radius: f32,
    launcher_position: String, launcher_placeholder: String);

trait Value: Sized {
    fn parse_value(s: &str) -> Option<Self>;
}
macro_rules! value {
    ($($t:ty),*) => {$(impl Value for $t {
        fn parse_value(s: &str) -> Option<Self> { s.parse().ok() }
    })*};
}
value!(String, u32, usize, f32, bool);
impl Value for Vec<String> {
    fn parse_value(s: &str) -> Option<Self> {
        Some(s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect())
    }
}

impl Config {
    fn apply(&mut self, ini: &str) -> Result<(), String> {
        let mut prefix = "";
        for (n, line) in ini.lines().enumerate() {
            let line = line.trim();
            let at = |e: String| format!("line {}: {e}", n + 1);
            match line {
                "" => {}
                _ if line.starts_with(['#', ';']) => {}
                "[bar]" => prefix = "",
                "[launcher]" => prefix = "launcher_",
                "[dock]" => prefix = "dock_",
                "[clock]" => prefix = "clock_",
                _ => {
                    let (k, v) = line.split_once('=')
                        .ok_or_else(|| at("expected key = value".into()))?;
                    self.set(&format!("{prefix}{}", k.trim()), v.trim()).map_err(at)?;
                }
            }
        }
        Ok(())
    }

    pub fn load() -> Result<Self, String> {
        let mut c = Self::default();
        c.apply(include_str!("../config.example.ini"))?;
        let base = std::env::var("XDG_CONFIG_HOME")
            .unwrap_or_else(|_| format!("{}/.config", std::env::var("HOME").unwrap_or_default()));
        let path = format!("{base}/rib/rib.ini");
        match std::fs::read_to_string(&path) {
            Ok(s) => c.apply(&s).map_err(|e| format!("{path}: {e}"))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let saved = std::fs::create_dir_all(format!("{base}/rib"))
                    .and_then(|_| std::fs::write(&path, include_str!("../config.example.ini")));
                if let Err(e) = saved {
                    eprintln!("rib: {path}: {e}");
                }
            }
            Err(e) => return Err(format!("{path}: {e}")),
        }
        if c.launcher_rows == 0 || c.launcher_row_height == 0 || c.launcher_width == 0 {
            return Err("launcher sizes must be above 0".into());
        }
        Ok(c)
    }
    pub fn now(&self, format: &str) -> String {
        use std::fmt::Write;
        let mut s = String::new();
        match write!(s, "{}", chrono::Local::now().format(format)) {
            Ok(()) => s,
            Err(_) => "bad time format".into(),
        }
    }
}

#[test]
fn parses_example() {
    let mut c = Config::default();
    c.apply(include_str!("../config.example.ini")).unwrap();
    assert_eq!((c.left, c.launcher_width), (vec!["launcher".to_string(), "dock".to_string()], 300));
    assert!(Config::default().apply("nope = 1").is_err());
}
