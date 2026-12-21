mod config;
mod icon;
mod launcher;
mod render;

use smithay_client_toolkit::{
    compositor::{CompositorHandler, CompositorState},
    delegate_compositor, delegate_keyboard, delegate_layer, delegate_pointer, delegate_seat, delegate_output, delegate_registry, delegate_shm,
    output::{OutputHandler, OutputState},
    reexports::{
        calloop::{generic::Generic, timer::{TimeoutAction, Timer}, EventLoop, Interest, Mode, PostAction},
        calloop_wayland_source::WaylandSource,
        client::{globals::registry_queue_init, protocol::{wl_keyboard, wl_output, wl_pointer, wl_seat, wl_shm, wl_surface},
                 Connection, QueueHandle},
    },
    registry::{ProvidesRegistryState, RegistryState},
    registry_handlers,
    seat::{keyboard::{KeyEvent, KeyboardHandler, Keysym, Modifiers},
           pointer::{PointerEvent, PointerEventKind, PointerHandler},
           Capability, SeatHandler, SeatState},
    shell::{wlr_layer::{Anchor, KeyboardInteractivity, Layer, LayerShell, LayerShellHandler, LayerSurface,
                        LayerSurfaceConfigure}, WaylandSurface},
    shm::{slot::SlotPool, Shm, ShmHandler},
};
use smithay_client_toolkit::reexports::client::{event_created_child, Dispatch};
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as toplevel, ZwlrForeignToplevelHandleV1 as Toplevel},
    zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1 as Manager},
};
use std::{os::unix::net::UnixDatagram, time::{Duration, Instant}};
use tiny_skia::PixmapMut;



struct Window {
    handle: Toplevel,
    app: launcher::App,
    active: bool,
    title: String,
}

struct Popup {
    layer: LayerSurface,
    width: u32,
    rows: Vec<(Option<Toplevel>, String)>,
    hot: Option<usize>,
}

fn toggle(w: &Window, seat: &wl_seat::WlSeat) {
    if w.active {
        w.handle.set_minimized();
    } else {
        w.handle.unset_minimized();
        w.handle.activate(seat);
    }
}

struct Bar {
    registry: RegistryState,
    outputs: OutputState,
    shm: Shm,
    pool: SlotPool,
    layer: LayerSurface,
    config: config::Config,
    renderer: render::Renderer,
    shown: [Vec<(String, String)>; 3],
    hits: Vec<(String, f32, f32)>,
    compositor: CompositorState,
    layer_shell: LayerShell,
    seats: SeatState,
    keyboard: Option<wl_keyboard::WlKeyboard>,
    pointer: Option<wl_pointer::WlPointer>,
    tooltip: Option<Popup>,
    leaving: Option<Instant>,
    hovered: Option<String>,
    menu: Option<launcher::Menu>,
    dock: Vec<Window>,
    width: u32,
    exit: bool,
}

impl Bar {
    fn texts(&self) -> [Vec<(String, String)>; 3] {
        let c = &self.config;
        [&c.left, &c.center, &c.right].map(|g| {
            g.iter().flat_map(|m| {
                let text = match m.as_str() {
                    "dock" if !c.dock_enabled => return Vec::new(),
                    "dock" => {
                        return self.dock.iter().enumerate().filter(|(i, w)| !w.app.name.is_empty() && !self.dock[..*i].iter().any(|o| o.app.name == w.app.name))
                            .map(|(i, _)| (format!("dock:{i}"), String::new())).collect();
                    }
                    "launcher" if !c.launcher_enabled => return Vec::new(),
                    "clock" if !c.clock_enabled => return Vec::new(),
                    "launcher" => c.launcher_icon.clone(),
                    "clock" => c.now(&c.clock_format),
                    other => format!("unknown: {other}"),
                };
                vec![(m.clone(), text)]
            }).collect()
        })
    }

    fn draw(&mut self) {
        if self.width == 0 {
            return;
        }
        let Self { pool, layer, renderer, shown, config, hits, width, dock, hovered, .. } = self;
        let icon = config.dock_icon_size.clamp(1, config.height.saturating_sub(4).max(1));
        let apps: Vec<_> = dock.iter()
            .map(|w| (w.app.name.as_str(), w.app.icon(&config.launcher_icon_theme, icon))).collect();
        present(pool, layer, *width, config.height,
                |pm| *hits = renderer.bar(pm, shown, &apps, icon, hovered.as_deref(), config));
    }

    fn draw_tooltip(&mut self) {
        let Some(popup) = &self.tooltip else { return };
        let (c, r) = (&self.config, &self.renderer);
        let h = c.height * popup.rows.len() as u32;
        present(&mut self.pool, &popup.layer, popup.width, h, |pm| {
            r.clear(pm);
            for (i, (_, text)) in popup.rows.iter().enumerate() {
                let top = (c.height * i as u32) as f32;
                if popup.hot == Some(i) {
                    r.highlight(pm, 2.0, top + 1.0, popup.width as f32 - 4.0, c.height as f32 - 2.0, c.hover_radius);
                }
                r.text(pm, text, c.padding, top + c.height as f32 / 2.0, c.font_size);
            }
        });
    }

    fn close_popup(&mut self) {
        self.tooltip = None;
        self.hovered = None;
        self.leaving = None;
        self.draw();
    }

    fn overlay(&self, qh: &QueueHandle<Self>, name: &str) -> LayerSurface {
        let surface = self.compositor.create_surface(qh);
        self.layer_shell.create_layer_surface(qh, surface, Layer::Overlay, Some(name), None)
    }

    fn item_at(&self, x: f64) -> Option<(String, f32)> {
        let slack = self.config.gap / 4.0;
        self.hits.iter()
            .find(|(n, a, b)| {
                let start = if n == "launcher" && *a <= self.config.padding { 0.0 } else { a - slack };
                (start..b + slack).contains(&(x as f32))
            })
            .map(|(n, a, _)| (n.clone(), *a))
    }

    fn hover(&mut self, qh: &QueueHandle<Self>, x: Option<f64>) {
        let item = x.and_then(|x| self.item_at(x));
        let name = item.as_ref().map(|i| i.0.clone());
        if name == self.hovered {
            return;
        }
        self.hovered = name;
        self.tooltip = None;
        self.draw();
        let Some((name, start)) = item else { return };
        let c = &self.config;
        let rows: Vec<(Option<Toplevel>, String)> = if name == "clock" {
            vec![(None, c.now(&c.tooltip_format))]
        } else {
            let app = name.strip_prefix("dock:").and_then(|i| i.parse::<usize>().ok());
            let Some(app) = app.and_then(|i| self.dock.get(i)) else { return };
            let same: Vec<_> = self.dock.iter().filter(|w| w.app.name == app.app.name).collect();
            if same.len() == 1 {
                vec![(None, app.app.name.clone())]
            } else {
                same.iter().map(|w| (Some(w.handle.clone()), w.title.chars().take(40).collect())).collect()
            }
        };
        let text = rows.iter().map(|r| self.renderer.width(&r.1, c.font_size)).fold(0.0, f32::max);
        let width = (text + c.padding * 2.0).ceil() as u32;
        let layer = self.overlay(qh, "rib-tooltip");
        let edge = if c.position == "bottom" { Anchor::BOTTOM } else { Anchor::TOP };
        let left = (start - c.padding).min(self.width as f32 - width as f32 - 4.0).max(0.0) as i32;
        let off = if rows.len() > 1 { 0 } else { 4 };
        layer.set_anchor(edge | Anchor::LEFT);
        layer.set_margin(off, 0, off, left);
        layer.set_size(width, c.height * rows.len() as u32);
        layer.commit();
        self.tooltip = Some(Popup { layer, width, rows, hot: None });
    }

    fn toggle_menu(&mut self, qh: &QueueHandle<Self>) {
        if !self.config.launcher_enabled || self.menu.take().is_some() {
            return;
        }
        let backdrop = self.overlay(qh, "rib-backdrop");
        backdrop.set_anchor(Anchor::TOP | Anchor::BOTTOM | Anchor::LEFT | Anchor::RIGHT);
        backdrop.set_exclusive_zone(-1);
        backdrop.commit();
        let layer = self.overlay(qh, "rib-launcher");
        let (w, h) = self.menu_size();
        layer.set_size(w, h);
        if self.config.launcher_position == "corner" {
            let edge = if self.config.position == "bottom" { Anchor::BOTTOM } else { Anchor::TOP };
            layer.set_anchor(edge | Anchor::LEFT);
            layer.set_margin(4, 4, 4, 4);
        }
        layer.set_keyboard_interactivity(KeyboardInteractivity::Exclusive);
        layer.commit();
        self.menu = Some(launcher::Menu::new(layer, backdrop));
    }

    fn menu_size(&self) -> (u32, u32) {
        let c = &self.config;
        (c.launcher_width, c.launcher_row_height * (c.launcher_rows as u32 + 1) + 12)
    }

    fn draw_menu(&mut self) {
        let (w, h) = self.menu_size();
        let Some(menu) = &self.menu else { return };
        let (c, r) = (&self.config, &self.renderer);
        let first = menu.selected.saturating_sub(c.launcher_rows - 1);
        let rows: Vec<_> = menu.matches().into_iter().skip(first).take(c.launcher_rows)
            .map(|a| (a.name.as_str(), a.icon(&c.launcher_icon_theme, c.launcher_icon_size))).collect();
        present(&mut self.pool, &menu.layer, w, h, |pm| {
            r.menu(pm, &menu.query, &rows, menu.selected - first, menu.caret, c)
        });
    }

    fn launch_selected(&mut self) {
        if let Some(menu) = self.menu.take() {
            if let Some(app) = menu.matches().get(menu.selected) {
                app.launch();
            }
        }
    }
}

fn present(pool: &mut SlotPool, layer: &LayerSurface, w: u32, h: u32,
           paint: impl FnOnce(&mut PixmapMut)) {
    let (wi, hi) = (w as i32, h as i32);
    let (buffer, canvas) = match pool.create_buffer(wi, hi, wi * 4, wl_shm::Format::Argb8888) {
        Ok(b) => b,
        Err(e) => return eprintln!("rib: buffer: {e}"),
    };
    if let Some(mut pm) = PixmapMut::from_bytes(canvas, w, h) {
        paint(&mut pm);
    }
    canvas.chunks_exact_mut(4).for_each(|p| p.swap(0, 2));
    let surface = layer.wl_surface();
    surface.damage_buffer(0, 0, wi, hi);
    if buffer.attach_to(surface).is_ok() {
        layer.commit();
    }
}

fn socket_path() -> String {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    format!("{dir}/rib-{display}.sock")
}

const BLINK: Duration = Duration::from_millis(500);

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let config = config::Config::load()?;
    let renderer = render::Renderer::new(&config)?;
    let conn = Connection::connect_to_env()?;
    let (globals, queue) = registry_queue_init(&conn)?;
    let qh: QueueHandle<Bar> = queue.handle();
    let compositor = CompositorState::bind(&globals, &qh)?;
    let layer_shell = LayerShell::bind(&globals, &qh)
        .map_err(|_| "compositor has no wlr-layer-shell")?;
    let shm = Shm::bind(&globals, &qh)?;

    let surface = compositor.create_surface(&qh);
    let layer = layer_shell.create_layer_surface(&qh, surface, Layer::Top, Some("rib"), None);
    let edge = if config.position == "bottom" { Anchor::BOTTOM } else { Anchor::TOP };
    layer.set_anchor(edge | Anchor::LEFT | Anchor::RIGHT);
    layer.set_size(0, config.height);
    layer.set_exclusive_zone(config.height as i32);
    layer.commit();

    let pool = SlotPool::new(1920 * config.height as usize * 4, &shm)?;
    let mut bar = Bar {
        registry: RegistryState::new(&globals),
        outputs: OutputState::new(&globals, &qh),
        seats: SeatState::new(&globals, &qh),
        shm, pool, layer, config, renderer, compositor, layer_shell,
        shown: Default::default(),
        hits: Vec::new(),
        keyboard: None,
        pointer: None,
        tooltip: None,
        leaving: None,
        hovered: None,
        menu: None,
        dock: Vec::new(),
        width: 0,
        exit: false,
    };
    if globals.bind::<Manager, _, _>(&qh, 1..=3, ()).is_err() {
        eprintln!("rib: compositor shares no window list, dock stays empty");
    }
    bar.shown = bar.texts();

    let mut events: EventLoop<Bar> = EventLoop::try_new()?;
    WaylandSource::new(conn, queue).insert(events.handle())?;
    events.handle().insert_source(Timer::immediate(), |_, _, bar| {
        let now = bar.texts();
        if now != bar.shown {
            bar.shown = now;
            bar.draw();
        }
        TimeoutAction::ToDuration(Duration::from_secs(1))
    })?;
    events.handle().insert_source(Timer::from_duration(BLINK), |_, _, bar| {
        if bar.leaving.is_some_and(|t| t.elapsed() >= BLINK / 2) {
            bar.close_popup();
        }
        if let Some(menu) = &mut bar.menu {
            menu.caret = !menu.caret;
            bar.draw_menu();
        }
        TimeoutAction::ToDuration(BLINK)
    })?;
    let path = socket_path();
    let _ = std::fs::remove_file(&path);
    let socket = UnixDatagram::bind(&path)?;
    socket.set_nonblocking(true)?;
    let source = Generic::new(socket, Interest::READ, Mode::Level);
    events.handle().insert_source(source, move |_, socket, bar| {
        while socket.recv(&mut [0; 8]).is_ok() {
            bar.toggle_menu(&qh);
        }
        Ok(PostAction::Continue)
    })?;
    while !bar.exit {
        events.dispatch(None, &mut bar)?;
    }
    Ok(())
}

fn main() {
    let result = match std::env::args().nth(1).as_deref() {
        None => run(),
        Some("launch") => UnixDatagram::unbound()
            .and_then(|s| s.send_to(b"launch", socket_path()))
            .map(|_| ())
            .map_err(|e| format!("is rib running? {e}").into()),
        Some(_) => Err("usage: rib [launch]".into()),
    };
    if let Err(e) = result {
        eprintln!("rib: {e}");
        std::process::exit(1);
    }
}

impl LayerShellHandler for Bar {
    fn closed(&mut self, _: &Connection, _: &QueueHandle<Self>, l: &LayerSurface) {
        if l.wl_surface() == self.layer.wl_surface() {
            self.exit = true;
        } else {
            self.tooltip = None;
            self.menu = None;
        }
    }
    fn configure(&mut self, _: &Connection, _: &QueueHandle<Self>, l: &LayerSurface,
                 c: LayerSurfaceConfigure, _: u32) {
        if l.wl_surface() == self.layer.wl_surface() {
            self.width = c.new_size.0;
            self.draw();
        } else if self.tooltip.as_ref().is_some_and(|t| t.layer.wl_surface() == l.wl_surface()) {
            self.draw_tooltip();
        } else if self.menu.as_ref().is_some_and(|m| m.backdrop.wl_surface() == l.wl_surface()) {
            let (w, h) = c.new_size;
            present(&mut self.pool, l, w, h, |pm| pm.fill(tiny_skia::Color::TRANSPARENT));
        } else {
            self.draw_menu();
        }
    }
}
impl SeatHandler for Bar {
    fn seat_state(&mut self) -> &mut SeatState { &mut self.seats }
    fn new_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
    fn new_capability(&mut self, _: &Connection, qh: &QueueHandle<Self>, seat: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard && self.keyboard.is_none() {
            self.keyboard = self.seats.get_keyboard(qh, &seat, None).ok();
        }
        if cap == Capability::Pointer && self.pointer.is_none() {
            self.pointer = self.seats.get_pointer(qh, &seat).ok();
        }
    }
    fn remove_capability(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat, cap: Capability) {
        if cap == Capability::Keyboard {
            if let Some(k) = self.keyboard.take() { k.release() }
        }
        if cap == Capability::Pointer {
            if let Some(p) = self.pointer.take() { p.release() }
        }
    }
    fn remove_seat(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_seat::WlSeat) {}
}
impl PointerHandler for Bar {
    fn pointer_frame(&mut self, _: &Connection, qh: &QueueHandle<Self>, _: &wl_pointer::WlPointer, events: &[PointerEvent]) {
        for e in events {
            let (x, y) = e.position;
            if &e.surface == self.layer.wl_surface() {
                match e.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        self.leaving = None;
                        self.hover(qh, Some(x));
                    }
                    PointerEventKind::Leave { .. } => {
                        if self.tooltip.as_ref().is_some_and(|t| t.rows.len() > 1) {
                            self.leaving = Some(Instant::now());
                        } else {
                            self.close_popup();
                        }
                    }
                    PointerEventKind::Press { button: 0x110, .. } => {
                        if self.item_at(x).is_some_and(|i| i.0 == "launcher") {
                            self.toggle_menu(qh);
                        }
                        let app = self.item_at(x)
                            .and_then(|(n, _)| n.strip_prefix("dock:")?.parse::<usize>().ok());
                        let seat = self.seats.seats().next();
                        if let (Some(i), Some(seat)) = (app, seat) {
                            let Some(name) = self.dock.get(i).map(|w| &w.app.name) else { continue };
                            let same: Vec<_> = self.dock.iter().filter(|w| w.app.name == *name).collect();
                            if let [w] = same[..] {
                                toggle(w, &seat);
                            } else {
                                let next = same.iter().position(|w| w.active).map_or(0, |a| (a + 1) % same.len());
                                same[next].handle.unset_minimized();
                                same[next].handle.activate(&seat);
                            }
                        }
                    }
                    _ => {}
                }
            } else if self.tooltip.as_ref().is_some_and(|t| t.layer.wl_surface() == &e.surface) {
                let row = (y.max(0.0) as u32 / self.config.height) as usize;
                match e.kind {
                    PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                        self.leaving = None;
                        if let Some(t) = self.tooltip.as_mut().filter(|t| t.rows.len() > 1 && t.hot != Some(row)) {
                            t.hot = Some(row);
                            self.draw_tooltip();
                        }
                    }
                    PointerEventKind::Leave { .. } => self.leaving = Some(Instant::now()),
                    PointerEventKind::Press { button: 0x110, .. } => {
                        let handle = self.tooltip.as_ref().and_then(|t| t.rows.get(row)?.0.as_ref());
                        let window = handle.and_then(|h| self.dock.iter().find(|w| w.handle == *h));
                        if let (Some(w), Some(seat)) = (window, self.seats.seats().next()) {
                            toggle(w, &seat);
                            self.close_popup();
                        }
                    }
                    _ => {}
                }
            } else if self.menu.as_ref().is_some_and(|m| m.backdrop.wl_surface() == &e.surface) {
                if let PointerEventKind::Press { .. } = e.kind {
                    self.menu = None;
                }
            } else if self.menu.as_ref().is_some_and(|m| m.layer.wl_surface() == &e.surface) {
                if let PointerEventKind::Press { button: 0x110, .. } = e.kind {
                    let (row, rows) = (self.config.launcher_row_height, self.config.launcher_rows);
                    let Some(menu) = &mut self.menu else { continue };
                    let Some(n) = (y as u32).checked_sub(row + 4).map(|y| (y / row) as usize) else { continue };
                    let i = menu.selected.saturating_sub(rows - 1) + n;
                    if n < rows && i < menu.matches().len() {
                        menu.selected = i;
                        self.launch_selected();
                    }
                }
            }
        }
    }
}
impl KeyboardHandler for Bar {
    fn enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32, _: &[u32], _: &[Keysym]) {}
    fn leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: &wl_surface::WlSurface, _: u32) {}
    fn press_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, e: KeyEvent) {
        let Some(menu) = &mut self.menu else { return };
        menu.caret = true;
        match e.keysym {
            Keysym::Escape => return self.menu = None,
            Keysym::Return | Keysym::KP_Enter => return self.launch_selected(),
            Keysym::Up => menu.selected = menu.selected.saturating_sub(1),
            Keysym::Down => menu.selected = (menu.selected + 1).min(menu.matches().len().saturating_sub(1)),
            Keysym::BackSpace => {
                menu.query.pop();
                menu.selected = 0;
            }
            _ => {
                let Some(text) = e.utf8.filter(|t| !t.chars().any(char::is_control)) else { return };
                menu.query.push_str(&text);
                menu.selected = 0;
            }
        }
        self.draw_menu();
    }
    fn release_key(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: KeyEvent) {}
    fn update_modifiers(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_keyboard::WlKeyboard, _: u32, _: Modifiers, _: u32) {}
}
impl CompositorHandler for Bar {
    fn scale_factor_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: i32) {}
    fn transform_changed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: wl_output::Transform) {}
    fn frame(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: u32) {}
    fn surface_enter(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
    fn surface_leave(&mut self, _: &Connection, _: &QueueHandle<Self>, _: &wl_surface::WlSurface, _: &wl_output::WlOutput) {}
}
impl OutputHandler for Bar {
    fn output_state(&mut self) -> &mut OutputState { &mut self.outputs }
    fn new_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn update_output(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
    fn output_destroyed(&mut self, _: &Connection, _: &QueueHandle<Self>, _: wl_output::WlOutput) {}
}
impl ShmHandler for Bar {
    fn shm_state(&mut self) -> &mut Shm { &mut self.shm }
}
impl ProvidesRegistryState for Bar {
    fn registry(&mut self) -> &mut RegistryState { &mut self.registry }
    registry_handlers![OutputState, SeatState];
}
delegate_compositor!(Bar);
delegate_output!(Bar);
delegate_shm!(Bar);
delegate_layer!(Bar);
delegate_registry!(Bar);
delegate_seat!(Bar);
delegate_keyboard!(Bar);
delegate_pointer!(Bar);

impl Dispatch<Manager, ()> for Bar {
    fn event(bar: &mut Self, _: &Manager, e: manager::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let manager::Event::Toplevel { toplevel } = e {
            bar.dock.push(Window { handle: toplevel, app: launcher::app_for(""), active: false, title: String::new() });
        }
    }
    event_created_child!(Bar, Manager, [manager::EVT_TOPLEVEL_OPCODE => (Toplevel, ())]);
}

impl Dispatch<Toplevel, ()> for Bar {
    fn event(bar: &mut Self, handle: &Toplevel, e: toplevel::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        let Some(i) = bar.dock.iter().position(|w| w.handle == *handle) else { return };
        let redraw = matches!(e, toplevel::Event::Done | toplevel::Event::Closed);
        match e {
            toplevel::Event::AppId { app_id } => bar.dock[i].app = launcher::app_for(&app_id),
            toplevel::Event::State { state } => {
                let active = toplevel::State::Activated as u32;
                bar.dock[i].active = state.chunks_exact(4).any(|b| u32::from_ne_bytes([b[0], b[1], b[2], b[3]]) == active);
            }
            toplevel::Event::Closed => {
                bar.dock.remove(i).handle.destroy();
                bar.hovered = None;
                bar.tooltip = None;
            }
            toplevel::Event::Title { title } => bar.dock[i].title = title,
            toplevel::Event::Done => {}
            _ => return,
        }
        if redraw {
            bar.shown = bar.texts();
            bar.draw();
        }
    }
}
