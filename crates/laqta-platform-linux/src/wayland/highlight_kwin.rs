//! The mouse highlighter on KDE Plasma's Wayland session. Wayland gives clients no global pointer
//! position, so a KWin script reports each pointer move over D-Bus, and the disc is a click-through
//! layer-shell surface moved to it. sway and GNOME have no such source, so the highlighter stays off there.

use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use ashpd::zbus::message::Type;
use ashpd::zbus::{Connection as Bus, MessageStream};
use futures_lite::{StreamExt, future};
use laqta_ports::PortError;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::{self, WlRegistry};
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy, QueueHandle};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, ZwlrLayerSurfaceV1};

use super::hover_kwin::{KWIN, fail, script_dir, within, write_private};
use crate::highlight::{DIAMETER, FILL_ALPHA, FILL_RGB, RING_RGB, RING_WIDTH};

/// How long loading the script may take.
const BUDGET: Duration = Duration::from_secs(2);
/// How often the thread looks at the stop flag while the pointer is still.
const TICK: Duration = Duration::from_millis(50);
const CALLBACK_PATH: &str = "/laqta/kwin/cursor";
const CALLBACK_IFACE: &str = "org.laqta.KWin";
const CALLBACK_MEMBER: &str = "cursor";

/// Sends the pointer's screen and its place on that screen, tab-separated, now and after each move.
/// Every so many moves it asks whether Laqta is still on the bus, and stops sending once it is not:
/// a Laqta that was killed never unloads the script.
const SCRIPT: &str = r#"(function () {
  let moves = 0;
  const send = () => {
    if (++moves % 200 === 0) {
      callDBus("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "NameHasOwner", "@NAME@", (has) => {
        if (!has) workspace.cursorPosChanged.disconnect(send);
      });
    }
    const p = workspace.cursorPos;
    const s = workspace.screenAt(p);
    if (!s) return;
    const g = s.geometry;
    callDBus("@NAME@", "@PATH@", "@IFACE@", "@MEMBER@", [s.name, Math.round(p.x - g.x), Math.round(p.y - g.y)].join("\t"));
  };
  workspace.cursorPosChanged.connect(send);
  send();
})();
"#;

/// The thread body: shows the disc and follows the pointer until `flag` is set, then unloads the script.
pub(crate) fn run(flag: Arc<AtomicBool>, ready: mpsc::Sender<Result<(), PortError>>) {
    let mut disc = match Disc::open() {
        Ok(disc) => disc,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    future::block_on(async {
        let bus = match Bus::session().await {
            Ok(bus) => bus,
            Err(e) => {
                let _ = ready.send(Err(fail(e)));
                return;
            }
        };
        let mut stream = MessageStream::from(&bus);
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let plugin = format!("laqta-highlight-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
        let path = script_dir().join(format!("{plugin}.js"));
        let owner = within(BUDGET, load(&bus, &path, &plugin)).await;
        match owner {
            Ok(owner) => {
                let _ = ready.send(Ok(()));
                follow(&flag, &bus, &mut stream, &owner, &mut disc).await;
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        }
        // Bounded: quitting Laqta waits for this thread, and a KWin that stopped answering must not hold it up.
        let unload = async {
            bus.call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), "unloadScript", &plugin)
                .await
                .map(|_| ())
                .map_err(fail)
        };
        let _ = within(BUDGET, unload).await;
        let _ = std::fs::remove_file(&path);
    });
}

/// Writes and starts the script; returns KWin's D-Bus name, the only sender whose calls count.
async fn load(bus: &Bus, path: &Path, plugin: &str) -> Result<String, PortError> {
    let name = bus.unique_name().ok_or_else(|| fail("no D-Bus name"))?.to_string();
    write_private(path, &script(&name)).map_err(fail)?;
    let script = path.to_str().ok_or_else(|| fail("script path is not UTF-8"))?;
    let owner: String = bus
        .call_method(Some("org.freedesktop.DBus"), "/org/freedesktop/DBus", Some("org.freedesktop.DBus"), "GetNameOwner", &KWIN)
        .await
        .map_err(fail)?
        .body()
        .deserialize()
        .map_err(fail)?;
    let reply =
        bus.call_method(Some(KWIN), "/Scripting", Some("org.kde.kwin.Scripting"), "loadScript", &(script, plugin)).await.map_err(fail)?;
    let id: i32 = reply.body().deserialize().map_err(fail)?;
    bus.call_method(Some(KWIN), format!("/Scripting/Script{id}").as_str(), Some("org.kde.kwin.Script"), "run", &()).await.map_err(fail)?;
    Ok(owner)
}

/// Moves the disc to each place the script reports until `flag` is set or a connection fails.
async fn follow(flag: &AtomicBool, bus: &Bus, stream: &mut MessageStream, owner: &str, disc: &mut Disc) {
    while !flag.load(Ordering::Acquire) {
        let next = future::or(async { stream.next().await.map(Some) }, async {
            async_io::Timer::after(TICK).await;
            Some(None)
        })
        .await;
        let message = match next {
            Some(Some(Ok(message))) => message,
            // The pointer is still: let the compositor's events in, then look at the flag again.
            Some(None) => {
                if let Err(e) = disc.sync() {
                    tracing::warn!("mouse highlighter stopped: {e}");
                    return;
                }
                continue;
            }
            Some(Some(Err(e))) => {
                tracing::warn!("mouse highlighter stopped: {e}");
                return;
            }
            None => return,
        };
        let header = message.header();
        let ours = header.message_type() == Type::MethodCall
            && header.sender().is_some_and(|s| s.as_str() == owner)
            && header.interface().is_some_and(|i| i.as_str() == CALLBACK_IFACE)
            && header.member().is_some_and(|m| m.as_str() == CALLBACK_MEMBER);
        if !ours {
            continue;
        }
        let _ = bus.reply(&header, &()).await;
        let Ok(text) = message.body().deserialize::<String>() else { continue };
        let Some((screen, x, y)) = parse(&text) else { continue };
        if let Err(e) = disc.show(screen, x, y) {
            tracing::warn!("mouse highlighter stopped: {e}");
            return;
        }
    }
}

fn script(name: &str) -> String {
    SCRIPT.replace("@NAME@", name).replace("@PATH@", CALLBACK_PATH).replace("@IFACE@", CALLBACK_IFACE).replace("@MEMBER@", CALLBACK_MEMBER)
}

/// The script's "screen\tx\ty".
fn parse(text: &str) -> Option<(&str, i32, i32)> {
    let mut fields = text.split('\t');
    let (screen, x, y) = (fields.next()?, fields.next()?.parse().ok()?, fields.next()?.parse().ok()?);
    fields.next().is_none().then_some((screen, x, y))
}

/// The disc: one layer-shell surface on the output under the pointer, made again when the pointer
/// crosses to another output, and moved by its margins.
struct Disc {
    queue: EventQueue<State>,
    state: State,
    compositor: WlCompositor,
    layers: ZwlrLayerShellV1,
    buffer: WlBuffer,
    /// No input region: clicks go to the windows under the disc.
    region: WlRegion,
    shown: Option<Shown>,
}

struct Shown {
    output: WlOutput,
    surface: WlSurface,
    layer: ZwlrLayerSurfaceV1,
}

impl Disc {
    fn open() -> Result<Self, PortError> {
        let wayland = |e: &dyn std::fmt::Display| PortError::Failed(format!("wayland: {e}"));
        let conn = Connection::connect_to_env().map_err(|e| wayland(&e))?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn).map_err(|e| wayland(&e))?;
        let qh = queue.handle();
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ()).map_err(|e| wayland(&e))?;
        let shm: WlShm = globals.bind(&qh, 1..=1, ()).map_err(|e| wayland(&e))?;
        let layers: ZwlrLayerShellV1 =
            globals.bind(&qh, 1..=4, ()).map_err(|_| PortError::Unsupported("the compositor has no layer shell".into()))?;
        let mut state = State { outputs: bind_outputs(&globals, &qh) };
        queue.roundtrip(&mut state).map_err(|e| wayland(&e))?;

        let buffer = disc_buffer(&shm, &qh).map_err(|e| wayland(&e))?;
        let region = compositor.create_region(&qh, ());
        Ok(Self { queue, state, compositor, layers, buffer, region, shown: None })
    }

    /// Puts the disc's centre at (`x`, `y`) on the output named `screen`, in logical pixels.
    fn show(&mut self, screen: &str, x: i32, y: i32) -> Result<(), PortError> {
        let Some(output) = self.state.output(screen) else {
            // An output this connection cannot name: hide the disc rather than leave it where the pointer was.
            self.hide();
            return self.queue.flush().map_err(|e| PortError::Failed(format!("wayland: {e}")));
        };
        if self.shown.as_ref().is_none_or(|shown| shown.output != output) {
            self.hide();
            self.shown = Some(self.make(output)?);
        }
        let Some(shown) = &self.shown else { return Ok(()) };
        let radius = i32::from(DIAMETER / 2);
        shown.layer.set_margin(y - radius, 0, 0, x - radius);
        shown.surface.commit();
        self.queue.flush().map_err(|e| PortError::Failed(format!("wayland: {e}")))
    }

    /// A new surface on `output`, configured and showing the disc.
    fn make(&mut self, output: WlOutput) -> Result<Shown, PortError> {
        let qh = self.queue.handle();
        let surface = self.compositor.create_surface(&qh, ());
        let layer = self.layers.get_layer_surface(&surface, Some(&output), Layer::Overlay, "laqta-highlight".into(), &qh, ());
        layer.set_size(u32::from(DIAMETER), u32::from(DIAMETER));
        layer.set_anchor(Anchor::Top | Anchor::Left);
        // Not pushed aside by panels: the margins are from the output's corner.
        layer.set_exclusive_zone(-1);
        surface.set_input_region(Some(&self.region));
        surface.commit();
        // The first configure comes back before the buffer may be attached; State acks it.
        self.queue.roundtrip(&mut self.state).map_err(|e| PortError::Failed(format!("wayland: {e}")))?;
        surface.attach(Some(&self.buffer), 0, 0);
        surface.damage_buffer(0, 0, i32::from(DIAMETER), i32::from(DIAMETER));
        Ok(Shown { output, surface, layer })
    }

    fn hide(&mut self) {
        if let Some(shown) = self.shown.take() {
            shown.layer.destroy();
            shown.surface.destroy();
        }
    }

    /// Reads what the compositor sent, so its events do not pile up while the pointer is still.
    fn sync(&mut self) -> Result<(), PortError> {
        self.queue.roundtrip(&mut self.state).map(|_| ()).map_err(|e| PortError::Failed(format!("wayland: {e}")))
    }
}

impl Drop for Disc {
    fn drop(&mut self) {
        self.hide();
        self.buffer.destroy();
        self.region.destroy();
        let _ = self.queue.flush();
    }
}

/// Every output, at version 4 when the compositor has it, which sends the name KWin's script reports.
fn bind_outputs(globals: &GlobalList, qh: &QueueHandle<State>) -> Vec<Output> {
    globals
        .contents()
        .clone_list()
        .into_iter()
        .filter(|global| global.interface == WlOutput::interface().name)
        .map(|global| bind_output(globals.registry(), global.name, global.version, qh))
        .collect()
}

fn bind_output(registry: &WlRegistry, id: u32, version: u32, qh: &QueueHandle<State>) -> Output {
    Output { id, output: registry.bind::<WlOutput, _, _>(id, version.min(4), qh, ()), name: None }
}

/// An output and the name it sent, kept by its registry id so it can go when the monitor does.
struct Output {
    id: u32,
    output: WlOutput,
    name: Option<String>,
}

/// The disc's pixels in a shared-memory buffer. The file is removed at once; the pool keeps it.
fn disc_buffer(shm: &WlShm, qh: &QueueHandle<State>) -> std::io::Result<WlBuffer> {
    use std::io::Write as _;
    use std::os::fd::AsFd as _;
    let side = i32::from(DIAMETER);
    let pixels = disc_pixels(u32::from(DIAMETER));
    let path = script_dir().join(format!("laqta-highlight-{}-{}.shm", std::process::id(), NEXT_SHM.fetch_add(1, Ordering::Relaxed)));
    let mut file = {
        use std::os::unix::fs::OpenOptionsExt as _;
        std::fs::OpenOptions::new().read(true).write(true).create_new(true).mode(0o600).open(&path)?
    };
    let _ = std::fs::remove_file(&path);
    file.write_all(&pixels)?;
    let size = i32::try_from(pixels.len()).map_err(std::io::Error::other)?;
    let pool: WlShmPool = shm.create_pool(file.as_fd(), size, qh, ());
    let buffer = pool.create_buffer(0, side, side, side * 4, Format::Argb8888, qh, ());
    pool.destroy();
    Ok(buffer)
}

static NEXT_SHM: AtomicU32 = AtomicU32::new(0);

/// The disc as premultiplied ARGB8888 in little-endian byte order (B, G, R, A): a translucent fill
/// inside an opaque ring, both with a one-pixel soft edge, like the X11 disc on a compositor.
fn disc_pixels(side: u32) -> Vec<u8> {
    let outer = f64::from(side) / 2.0;
    let inner = outer - f64::from(RING_WIDTH);
    let mut out = Vec::with_capacity(side as usize * side as usize * 4);
    for py in 0..side {
        for px in 0..side {
            let (dx, dy) = (f64::from(px) + 0.5 - outer, f64::from(py) + 0.5 - outer);
            let d = dx.hypot(dy);
            let cover = |edge: f64| (edge - d + 0.5).clamp(0.0, 1.0);
            let (ring, fill) = (cover(outer) - cover(inner), cover(inner) * f64::from(FILL_ALPHA) / 255.0);
            let channel = |r: u8, f: u8| (f64::from(r) * ring + f64::from(f) * fill).round() as u8;
            out.extend([
                channel(RING_RGB.2, FILL_RGB.2),
                channel(RING_RGB.1, FILL_RGB.1),
                channel(RING_RGB.0, FILL_RGB.0),
                ((ring + fill) * 255.0).round() as u8,
            ]);
        }
    }
    out
}

struct State {
    outputs: Vec<Output>,
}

impl State {
    /// The output KWin calls `name`; the only one when the compositor sends no names.
    fn output(&self, name: &str) -> Option<WlOutput> {
        let named = self.outputs.iter().find(|o| o.name.as_deref() == Some(name));
        let only = || (self.outputs.len() == 1).then(|| &self.outputs[0]);
        named.or_else(only).map(|o| o.output.clone())
    }
}

/// Monitors plugged in or out while the highlighter runs.
impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        state: &mut Self,
        registry: &WlRegistry,
        event: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global { name, interface, version } if interface == WlOutput::interface().name => {
                state.outputs.push(bind_output(registry, name, version, qh));
            }
            wl_registry::Event::GlobalRemove { name } => state.outputs.retain(|o| o.id != name),
            _ => {}
        }
    }
}

impl Dispatch<WlOutput, ()> for State {
    fn event(state: &mut Self, output: &WlOutput, event: wl_output::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let wl_output::Event::Name { name } = event
            && let Some(entry) = state.outputs.iter_mut().find(|o| &o.output == output)
        {
            entry.name = Some(name);
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(_: &mut Self, layer: &ZwlrLayerSurfaceV1, event: zwlr_layer_surface_v1::Event, _: &(), _: &Connection, _: &QueueHandle<Self>) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
        }
    }
}

wayland_client::delegate_noop!(State: WlCompositor);
wayland_client::delegate_noop!(State: ignore WlShm);
wayland_client::delegate_noop!(State: WlShmPool);
wayland_client::delegate_noop!(State: ignore WlBuffer);
wayland_client::delegate_noop!(State: WlRegion);
wayland_client::delegate_noop!(State: ignore WlSurface);
wayland_client::delegate_noop!(State: ZwlrLayerShellV1);

#[cfg(test)]
mod tests {
    use super::*;

    /// Needs a sway session (layer shell and output names, as KWin has):
    /// `cargo test -p laqta-platform-linux -- --ignored a_monitor_plugged_in`.
    #[test]
    #[ignore = "needs a running sway"]
    fn a_monitor_plugged_in_while_the_disc_runs_can_show_it() {
        let swaymsg = |command: &str| {
            let done = std::process::Command::new("swaymsg").arg(command).status().expect("swaymsg");
            assert!(done.success(), "swaymsg {command}");
        };
        let names = |disc: &Disc| disc.state.outputs.iter().filter_map(|o| o.name.clone()).collect::<Vec<_>>();
        let mut disc = Disc::open().expect("the disc opens");
        let before = names(&disc);
        swaymsg("create_output");
        // The new output's global, then its name.
        disc.sync().expect("sync");
        disc.sync().expect("sync");
        let added = names(&disc).into_iter().find(|name| !before.contains(name)).expect("the new monitor is known");
        disc.show(&added, 20, 20).expect("shown");
        assert!(disc.shown.as_ref().is_some_and(|shown| disc.state.output(&added).as_ref() == Some(&shown.output)));
        swaymsg(&format!("output {added} unplug"));
        disc.sync().expect("sync");
        assert_eq!(names(&disc), before, "the unplugged monitor is gone");
    }

    fn at(pixels: &[u8], side: u32, x: u32, y: u32) -> [u8; 4] {
        let i = ((y * side + x) * 4) as usize;
        [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
    }

    #[test]
    fn the_disc_is_a_translucent_fill_in_an_opaque_ring() {
        let side = u32::from(DIAMETER);
        let pixels = disc_pixels(side);
        assert_eq!(pixels.len(), (side * side * 4) as usize);
        // The centre: yellow at the fill's alpha, premultiplied (B, G, R, A).
        assert_eq!(at(&pixels, side, side / 2, side / 2), [0, FILL_ALPHA, FILL_ALPHA, FILL_ALPHA]);
        // The ring, a pixel in from the left edge of the middle row: opaque orange.
        assert_eq!(at(&pixels, side, 1, side / 2), [RING_RGB.2, RING_RGB.1, RING_RGB.0, 255]);
        // A corner is outside the disc.
        assert_eq!(at(&pixels, side, 0, 0), [0, 0, 0, 0]);
    }

    #[test]
    fn the_script_names_this_connection() {
        let script = script(":1.7");
        assert!(script.contains(r#"callDBus(":1.7", "/laqta/kwin/cursor", "org.laqta.KWin", "cursor""#));
        assert!(!script.contains('@'));
    }

    #[test]
    fn a_report_is_a_screen_and_a_place_on_it() {
        assert_eq!(parse("DP-1\t640\t-3"), Some(("DP-1", 640, -3)));
        assert_eq!(parse("DP-1\t640"), None);
        assert_eq!(parse("DP-1\tx\t3"), None);
        assert_eq!(parse("DP-1\t1\t2\t3"), None);
    }
}
