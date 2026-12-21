use resvg::{tiny_skia::{Pixmap, PixmapPaint, Transform}, usvg};
use std::path::{Path, PathBuf};

fn find(name: &str, theme: &str) -> Option<PathBuf> {
    if name.starts_with('/') {
        return Some(name.into());
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let user = std::env::var("XDG_DATA_HOME").unwrap_or_else(|_| format!("{home}/.local/share"));
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    let data: Vec<&str> = std::iter::once(user.as_str()).chain(system.split(':')).collect();
    let themes = [theme, "hicolor"];
    for theme in themes.iter().filter(|t| !t.is_empty()) {
        for dir in &data {
            for size in ["scalable", "48", "64", "128", "256", "32", "24"] {
                let sized = if size == "scalable" { size.to_string() } else { format!("{size}x{size}") };
                for sub in [format!("{sized}/apps"), format!("apps/{size}")] {
                    for ext in ["svg", "png"] {
                        let path = PathBuf::from(format!("{dir}/icons/{theme}/{sub}/{name}.{ext}"));
                        if path.is_file() {
                            return Some(path);
                        }
                    }
                }
            }
        }
    }
    ["svg", "png"].iter()
        .map(|ext| PathBuf::from(format!("/usr/share/pixmaps/{name}.{ext}")))
        .find(|p| p.is_file())
}

pub fn load(name: &str, theme: &str, size: u32) -> Option<Pixmap> {
    if name.is_empty() {
        return None;
    }
    let path = find(name, theme)?;
    let mut out = Pixmap::new(size, size)?;
    if path.extension() == Some("svg".as_ref()) {
        svg(&path, &mut out)?;
    } else {
        let png = Pixmap::load_png(&path).ok()?;
        let scale = size as f32 / png.width().max(png.height()) as f32;
        let paint = PixmapPaint { quality: resvg::tiny_skia::FilterQuality::Bicubic, ..Default::default() };
        out.draw_pixmap(0, 0, png.as_ref(), &paint, Transform::from_scale(scale, scale), None);
    }
    Some(out)
}

fn svg(path: &Path, out: &mut Pixmap) -> Option<()> {
    let data = std::fs::read(path).ok()?;
    let tree = usvg::Tree::from_data(&data, &usvg::Options::default()).ok()?;
    let s = tree.size();
    let scale = out.width() as f32 / s.width().max(s.height());
    resvg::render(&tree, Transform::from_scale(scale, scale), &mut out.as_mut());
    Some(())
}
