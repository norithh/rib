use crate::config::Config;
use fontdue::{Font, FontSettings};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, PixmapMut, PixmapPaint, Transform};

pub struct Renderer {
    font: Font,
    bg: Color,
    fg: [u8; 3],
    selected: [u8; 3],
    hover: [u8; 3],
    launcher: [u8; 3],
}

fn hex(s: &str) -> Result<[u8; 3], String> {
    let h = s.trim_start_matches('#');
    match u32::from_str_radix(h, 16) {
        Ok(v) if h.len() == 6 => Ok([(v >> 16) as u8, (v >> 8) as u8, v as u8]),
        _ => Err(format!("bad color {s}, expected #rrggbb")),
    }
}

impl Renderer {
    pub fn new(c: &Config) -> Result<Self, String> {
        let bytes = std::fs::read(&c.font).map_err(|e| format!("font {}: {e}", c.font))?;
        let [r, g, b] = hex(&c.background)?;
        Ok(Self {
            font: Font::from_bytes(bytes, FontSettings::default())?,
            bg: Color::from_rgba8(r, g, b, 255),
            fg: hex(&c.foreground)?,
            selected: hex(&c.launcher_selected)?,
            hover: hex(&c.hover)?,
            launcher: hex(&c.launcher_color)?,
        })
    }

    fn dim(&self) -> [u8; 3] {
        let bg = self.bg.to_color_u8();
        let bg = [bg.red(), bg.green(), bg.blue()];
        std::array::from_fn(|i| ((self.fg[i] as u16 + bg[i] as u16) / 2) as u8)
    }

    pub fn width(&self, s: &str, size: f32) -> f32 {
        s.chars().map(|c| self.font.metrics(c, size).advance_width).sum()
    }

    pub fn text(&self, pm: &mut PixmapMut, s: &str, x: f32, mid: f32, size: f32) {
        self.colored(pm, s, x, mid, size, self.fg);
    }

    fn colored(&self, pm: &mut PixmapMut, s: &str, mut x: f32, mid: f32, size: f32, color: [u8; 3]) {
        let (w, h) = (pm.width() as i32, pm.height() as i32);
        let line = self.font.horizontal_line_metrics(size);
        let base = line.map_or(mid + size * 0.35, |l| mid + (l.ascent + l.descent) / 2.0);
        let data = pm.data_mut();
        for c in s.chars() {
            let (m, bitmap) = self.font.rasterize(c, size);
            let gx = x.round() as i32 + m.xmin;
            let gy = base.round() as i32 - m.ymin - m.height as i32;
            for (i, &a) in bitmap.iter().enumerate() {
                let px = gx + (i % m.width) as i32;
                let py = gy + (i / m.width) as i32;
                if px < 0 || py < 0 || px >= w || py >= h {
                    continue;
                }
                let o = ((py * w + px) * 4) as usize;
                for k in 0..3 {
                    let (old, new, a) = (data[o + k] as u32, color[k] as u32, a as u32);
                    data[o + k] = ((new * a + old * (255 - a)) / 255) as u8;
                }
            }
            x += m.advance_width;
        }
    }

    pub fn highlight(&self, pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, r: f32) {
        round_rect(pm, x, y, w, h, r, self.hover);
    }

    pub fn clear(&self, pm: &mut PixmapMut) {
        pm.fill(self.bg);
    }

    pub fn bar(&self, pm: &mut PixmapMut, groups: &[Vec<(String, String)>; 3],
               apps: &[(&str, Option<&Pixmap>)], icon: u32, hovered: Option<&str>, c: &Config)
        -> Vec<(String, f32, f32)> {
        self.clear(pm);
        let mid = pm.height() as f32 / 2.0;
        let mut hits = Vec::new();
        let size = |name: &str| if name == "launcher" { c.launcher_size } else { c.font_size };
        let width = |name: &str, s: &str| {
            if name.starts_with("dock:") { icon as f32 } else { self.width(s, size(name)) }
        };
        let gap = |a: &str, b: &str| {
            if a.starts_with("dock:") && b.starts_with("dock:") { c.dock_gap } else { c.gap }
        };
        for (i, items) in groups.iter().enumerate() {
            let total: f32 = items.iter().map(|(n, s)| width(n, s)).sum::<f32>()
                + items.windows(2).map(|p| gap(&p[0].0, &p[1].0)).sum::<f32>();
            let mut x = match i {
                0 => c.padding,
                1 => (pm.width() as f32 - total) / 2.0,
                _ => pm.width() as f32 - c.padding - total,
            };
            for (n, (name, s)) in items.iter().enumerate() {
                if n > 0 {
                    x += gap(&items[n - 1].0, name);
                }
                let w = width(name, s);
                if hovered == Some(name.as_str()) && name != "clock" {
                    let slack = c.gap / 4.0;
                    round_rect(pm, x - slack, 1.0, w + slack * 2.0, pm.height() as f32 - 2.0, c.hover_radius, self.hover);
                }
                match name.strip_prefix("dock:").and_then(|i| i.parse::<usize>().ok()) {
                    Some(app) => match apps[app] {
                        (_, Some(p)) => {
                            let y = (pm.height() as i32 - icon as i32) / 2;
                            pm.draw_pixmap(x.round() as i32, y, p.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
                        }
                        (app_name, None) => {
                            let letter: String = app_name.chars().take(1).collect();
                            self.text(pm, &letter, x, mid, c.font_size);
                        }
                    },
                    None => {
                        let color = if name == "launcher" { self.launcher } else { self.fg };
                        self.colored(pm, s, x, mid, size(name), color);
                    }
                }
                hits.push((name.clone(), x, x + w));
                x += w;
            }
        }
        hits
    }

    pub fn menu(&self, pm: &mut PixmapMut, query: &str, apps: &[(&str, Option<&Pixmap>)], selected: usize, caret: bool, c: &Config) {
        let (w, h) = (pm.width() as f32, pm.height() as f32);
        let row = c.launcher_row_height as f32;
        let (pad, r) = (c.padding + 6.0, c.launcher_radius);
        pm.fill(Color::TRANSPARENT);
        let bg = self.bg.to_color_u8();
        round_rect(pm, 0.0, 0.0, w, h, r, [bg.red(), bg.green(), bg.blue()]);
        if query.is_empty() {
            self.colored(pm, &c.launcher_placeholder, pad, row / 2.0, c.font_size, self.dim());
        }
        self.text(pm, query, pad, row / 2.0, c.font_size);
        if caret {
            let x = (pad + self.width(query, c.font_size)).round();
            let h = (c.font_size * 1.2).round();
            round_rect(pm, x, ((row - h) / 2.0).round(), 2.0, h, 0.0, self.fg);
        }
        let size = c.launcher_icon_size;
        let text_x = if size > 0 { pad + size as f32 + 10.0 } else { pad };
        for (i, &(name, icon)) in apps.iter().enumerate() {
            let top = row * (i + 1) as f32 + 4.0;
            let mid = top + row / 2.0;
            if i == selected {
                round_rect(pm, 6.0, top, w - 12.0, row, r, self.selected);
            }
            self.text(pm, name, text_x, mid, c.font_size);
            if let Some(icon) = icon {
                let y = (mid - size as f32 / 2.0) as i32;
                pm.draw_pixmap(pad as i32, y, icon.as_ref(), &PixmapPaint::default(), Transform::identity(), None);
            }
        }
    }
}

fn round_rect(pm: &mut PixmapMut, x: f32, y: f32, w: f32, h: f32, r: f32, [cr, cg, cb]: [u8; 3]) {
    let r = r.clamp(0.0, w.min(h) / 2.0);
    let (x1, y1) = (x + w, y + h);
    let mut p = PathBuilder::new();
    p.move_to(x + r, y);
    p.line_to(x1 - r, y);
    p.quad_to(x1, y, x1, y + r);
    p.line_to(x1, y1 - r);
    p.quad_to(x1, y1, x1 - r, y1);
    p.line_to(x + r, y1);
    p.quad_to(x, y1, x, y1 - r);
    p.line_to(x, y + r);
    p.quad_to(x, y, x + r, y);
    p.close();
    let mut paint = Paint::default();
    paint.set_color_rgba8(cr, cg, cb, 255);
    paint.anti_alias = true;
    if let Some(path) = p.finish() {
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}
