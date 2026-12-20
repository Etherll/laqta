//! Finds the outputs whose captures hold raw HDR pixels. The color management protocol says which
//! outputs are in HDR mode, but nothing says what a capture of one holds: wlroots hands over the raw
//! PQ buffer and Hyprland an sRGB picture. So Laqta measures it: it shows a dot in the output's corner,
//! white and then black, captures it, and reads what white became. That takes a few frames, once for
//! each output and again when the compositor describes the output differently.

use std::cell::Cell;
use std::collections::HashMap;
use std::fs::File;
use std::os::fd::AsFd as _;
use std::os::unix::fs::FileExt as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use libwayshot::WayshotConnection;
use wayland_client::globals::{GlobalList, GlobalListContents, registry_queue_init};
use wayland_client::protocol::wl_buffer::WlBuffer;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::protocol::wl_compositor::WlCompositor;
use wayland_client::protocol::wl_output::{self, WlOutput};
use wayland_client::protocol::wl_region::WlRegion;
use wayland_client::protocol::wl_registry::WlRegistry;
use wayland_client::protocol::wl_shm::{Format, WlShm};
use wayland_client::protocol::wl_shm_pool::WlShmPool;
use wayland_client::protocol::wl_surface::WlSurface;
use wayland_client::{Connection, Dispatch, EventQueue, Proxy as _, QueueHandle, WEnum, delegate_noop};
use wayland_protocols::wp::color_management::v1::client::wp_color_management_output_v1::WpColorManagementOutputV1;
use wayland_protocols::wp::color_management::v1::client::wp_color_manager_v1::{TransferFunction, WpColorManagerV1};
use wayland_protocols::wp::color_management::v1::client::wp_image_description_info_v1::{self, WpImageDescriptionInfoV1};
use wayland_protocols::wp::color_management::v1::client::wp_image_description_v1::{self, WpImageDescriptionV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_shell_v1::{Layer, ZwlrLayerShellV1};
use wayland_protocols_wlr::layer_shell::v1::client::zwlr_layer_surface_v1::{self, Anchor, ZwlrLayerSurfaceV1};

use super::capture_wayshot;
use super::hdr::pq_to_nits;

/// The white level wlroots uses, taken when the dot could not be measured on sway.
const WLROOTS_WHITE_NITS: f32 = 203.0;
/// The dot's side in logical pixels.
const DOT: i32 = 4;
/// How long to wait for the compositor at each step: to show the dot, and for the dot's colour.
const PATIENCE: Duration = Duration::from_millis(400);
/// How long the dot has to keep its colour before it is read: a compositor may fade the dot in.
const SETTLE: Duration = Duration::from_millis(50);
/// How long a failed measurement stands. Trying again can take `PATIENCE` and show the dot.
const RETRY: Duration = Duration::from_secs(30);

/// What the captures of an HDR output hold.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Capture {
    /// The compositor converts them to SDR.
    Converted,
    /// The output's own PQ pixels, with SDR white at this many cd/m².
    Raw(f32),
}

/// An HDR output as the compositor describes it. What was measured holds for as long as this does.
#[derive(Clone, Debug, Default, PartialEq)]
struct HdrOutput {
    name: String,
    /// Names the monitor, so that another one on the same connector is measured again.
    description: String,
    /// The luminances in its image description, the level of SDR white among them.
    luminances: Vec<u32>,
}

/// What the captures of one HDR output hold.
struct Known {
    output: HdrOutput,
    capture: Capture,
    /// Set when the measurement failed and `capture` is a guess: when to measure again.
    retry: Option<Instant>,
}

static KNOWN: Mutex<Vec<Known>> = Mutex::new(Vec::new());

/// The outputs whose captures hold raw PQ pixels, by name, with the luminance of SDR white in cd/m².
/// Measuring one shows the dot, so it is done only with `dot`. Without it an output that is new, or
/// whose measurement failed, stays unmeasured until a call that has it.
pub fn raw_outputs(conn: &WayshotConnection, dot: bool) -> HashMap<String, f32> {
    // Held while measuring, so that two captures at once do not both show a dot.
    let Ok(mut known) = KNOWN.lock() else { return HashMap::new() };
    match hdr_outputs() {
        Ok(hdr) => {
            let sway = std::env::var_os("SWAYSOCK").is_some_and(|s| !s.is_empty());
            update(&mut known, hdr, dot.then(Instant::now), sway, |name| measure(conn, name));
        }
        // A compositor too busy to answer still has the outputs it had.
        Err(e) => tracing::debug!("cannot tell which outputs are in HDR mode ({e}); taking them as they were"),
    }
    let raw = known.iter().filter_map(|k| match k.capture {
        Capture::Raw(white) => Some((k.output.name.clone(), white)),
        Capture::Converted => None,
    });
    raw.collect()
}

/// Brings `known` in line with the outputs in HDR mode. With a `now` it measures the new ones, the
/// ones the compositor describes differently, and the ones whose failed measurement is due again.
/// Without one it measures nothing: a new output is unmeasured, and due as soon as there is a `now`.
/// `sway` says the compositor is sway, which is known to hand over raw pixels.
fn update(
    known: &mut Vec<Known>,
    hdr: Vec<HdrOutput>,
    now: Option<Instant>,
    sway: bool,
    mut measure: impl FnMut(&str) -> Result<Capture, Error>,
) {
    known.retain(|k| hdr.contains(&k.output) && !k.retry.is_some_and(|at| now.is_some_and(|now| now >= at)));
    for output in hdr {
        if known.iter().any(|k| k.output == output) {
            continue;
        }
        let measured = if now.is_some() { measure(&output.name) } else { Err("the dot may not show now".into()) };
        let (capture, retry) = match measured {
            Ok(capture) => {
                tracing::info!(output = %output.name, ?capture, "measured an HDR output");
                (capture, None)
            }
            Err(e) => {
                // Converting pixels that are already sRGB ruins them, so an unmeasured output is
                // converted only where the pixels are known to be raw.
                let capture = if sway { Capture::Raw(WLROOTS_WHITE_NITS) } else { Capture::Converted };
                tracing::info!(output = %output.name, ?capture, "could not measure an HDR output ({e})");
                (capture, Some(Instant::now() + if now.is_some() { RETRY } else { Duration::ZERO }))
            }
        };
        known.push(Known { output, capture, retry });
    }
}

type Error = Box<dyn std::error::Error>;

/// The outputs the compositor drives with PQ.
fn hdr_outputs() -> Result<Vec<HdrOutput>, Error> {
    let conn = Connection::connect_to_env()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
    let qh = queue.handle();
    let Ok(manager) = globals.bind::<WpColorManagerV1, _, _>(&qh, 1..=1, ()) else { return Ok(Vec::new()) };
    let mut state = State::default();
    for (i, output) in bind_outputs(&globals, &qh).iter().enumerate() {
        manager.get_output(output, &qh, ()).get_image_description(&qh, i);
        state.unanswered += 1;
    }
    // The description, then what is in it: two round trips, however long a busy compositor takes
    // over them. An output it has not described by then is not known to be SDR.
    let deadline = Instant::now() + PATIENCE;
    let mut trips = 0;
    while state.unanswered > 0 {
        if trips >= 2 && Instant::now() > deadline {
            return Err("the compositor did not describe its outputs in time".into());
        }
        queue.roundtrip(&mut state)?;
        trips += 1;
    }
    Ok(state.pq.iter().filter_map(|i| state.outputs.get(i).cloned()).collect())
}

/// Shows the dot and reads what a capture makes of it.
fn measure(conn: &WayshotConnection, name: &str) -> Result<Capture, Error> {
    let output = conn.get_all_outputs().iter().find(|o| o.name == name).ok_or("the output is gone")?;
    let last = Cell::new([0.0; 3]);
    let read = || -> Result<[f32; 3], Error> {
        last.set(capture_wayshot::raw_frame(conn, output, false)?.pixel(1, 1));
        Ok(last.get())
    };
    // Read before the dot shows, so a desktop that cannot be captured this way never sees a dot.
    let under = read()?;
    let mut dot = Dot::show(name)?;
    let found = (|| {
        let white = read_until(&read, SETTLE, |px| classify(px, [0.0; 3]).is_some())?;
        dot.paint(0)?;
        let black = read_until(&read, Duration::ZERO, |px| classify(white, px).is_some())?;
        classify(white, black).ok_or_else(|| Error::from("the dot was not read"))
    })();
    let shown = last.get();
    dot.hide()?;
    // A compositor may fade the dot out. It is gone once the corner is as it was, or has stopped
    // changing.
    let deadline = Instant::now() + PATIENCE;
    let mut before = None;
    while let Ok(px) = read()
        && !near(px, under)
        && (near(px, shown) || before != Some(px))
        && Instant::now() < deadline
    {
        before = Some(px);
    }
    found
}

/// Captures until the dot's pixel has a value that is `wanted` and has kept it for `hold`: a
/// compositor may fade the dot in, and a value it passes through is not the dot's.
fn read_until(read: &impl Fn() -> Result<[f32; 3], Error>, hold: Duration, wanted: impl Fn([f32; 3]) -> bool) -> Result<[f32; 3], Error> {
    let deadline = Instant::now() + PATIENCE;
    let mut held: Option<([f32; 3], Instant)> = None;
    loop {
        let px = read()?;
        let since = match held {
            Some((was, since)) if was == px => since,
            _ => Instant::now(),
        };
        if wanted(px) && since.elapsed() >= hold {
            return Ok(px);
        }
        if Instant::now() > deadline {
            return Err(format!("the dot came back as {px:?}").into());
        }
        held = Some((px, since));
    }
}

/// What a capture holds, from the encoded values (`0.0..=1.0`) that the dot's pixel has in it while
/// the dot is white and while it is black. `None` when the pixel cannot be the dot: something that
/// covers it stays as it is when the dot turns black.
fn classify(white: [f32; 3], black: [f32; 3]) -> Option<Capture> {
    if !near(black, [0.0; 3]) {
        return None;
    }
    let (low, high) = white.iter().fold((1.0f32, 0.0f32), |(low, high), c| (low.min(*c), high.max(*c)));
    if high - low > 0.02 {
        return None;
    }
    if low > 0.97 {
        return Some(Capture::Converted);
    }
    let nits = pq_to_nits(high);
    (80.0..=1000.0).contains(&nits).then_some(Capture::Raw(nits))
}

/// Whether two pixels are the same colour, give or take what a still desktop changes between frames.
fn near(a: [f32; 3], b: [f32; 3]) -> bool {
    a.iter().zip(b).all(|(a, b)| (a - b).abs() <= 0.02)
}

/// A square in the top left corner of an output, above everything, that takes no input.
struct Dot {
    queue: EventQueue<State>,
    state: State,
    shm: WlShm,
    layer: ZwlrLayerSurfaceV1,
    surface: WlSurface,
}

impl Dot {
    /// Returns once a white dot is on the screen.
    fn show(name: &str) -> Result<Self, Error> {
        let conn = Connection::connect_to_env()?;
        let (globals, mut queue) = registry_queue_init::<State>(&conn)?;
        let qh = queue.handle();
        let mut state = State::default();
        let compositor: WlCompositor = globals.bind(&qh, 1..=4, ())?;
        let shm: WlShm = globals.bind(&qh, 1..=1, ())?;
        let shell: ZwlrLayerShellV1 = globals.bind(&qh, 1..=1, ())?;
        let outputs = bind_outputs(&globals, &qh);
        queue.roundtrip(&mut state)?;
        let output = outputs.iter().enumerate().find(|(i, _)| state.outputs.get(i).is_some_and(|o| o.name == name));
        let (_, output) = output.ok_or("the output is gone")?;

        let surface = compositor.create_surface(&qh, ());
        let layer = shell.get_layer_surface(&surface, Some(output), Layer::Overlay, "laqta-hdr-probe".into(), &qh, ());
        layer.set_size(DOT as u32, DOT as u32);
        layer.set_anchor(Anchor::Top | Anchor::Left);
        // Over the panels, not beside them.
        layer.set_exclusive_zone(-1);
        let nothing = compositor.create_region(&qh, ());
        surface.set_input_region(Some(&nothing));
        nothing.destroy();
        surface.commit();
        let mut dot = Dot { queue, state, shm, layer, surface };
        dot.wait(|state| state.configured)?;
        dot.paint(0xFF)?;
        Ok(dot)
    }

    /// Fills the dot with a grey, from 0 for black to 255 for white. Returns once it is on the screen.
    fn paint(&mut self, grey: u8) -> Result<(), Error> {
        let qh = self.queue.handle();
        let bytes = DOT * DOT * 4;
        let file: File = capture_wayshot::shared_memory(bytes as u64)?;
        file.write_all_at(&vec![grey; bytes as usize], 0)?;
        let pool = self.shm.create_pool(file.as_fd(), bytes, &qh, ());
        let buffer = pool.create_buffer(0, DOT, DOT, DOT * 4, Format::Xrgb8888, &qh, ());
        pool.destroy();
        self.surface.attach(Some(&buffer), 0, 0);
        self.surface.damage(0, 0, DOT, DOT);
        self.surface.frame(&qh, ());
        self.surface.commit();
        self.state.shown = false;
        self.wait(|state| state.shown)
    }

    fn wait(&mut self, ready: impl Fn(&State) -> bool) -> Result<(), Error> {
        let deadline = Instant::now() + PATIENCE;
        loop {
            self.queue.roundtrip(&mut self.state)?;
            if ready(&self.state) {
                return Ok(());
            }
            if Instant::now() > deadline {
                return Err("the compositor did not show the dot in time".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    /// Returns once the compositor has been told to take the dot away.
    fn hide(mut self) -> Result<(), Error> {
        self.layer.destroy();
        self.surface.destroy();
        self.queue.roundtrip(&mut self.state)?;
        Ok(())
    }
}

/// Binds every output, with its index in the result as its user data.
fn bind_outputs(globals: &GlobalList, qh: &QueueHandle<State>) -> Vec<WlOutput> {
    let outputs = globals.contents().clone_list().into_iter().filter(|g| g.interface == WlOutput::interface().name && g.version >= 4);
    outputs.enumerate().map(|(i, g)| globals.registry().bind(g.name, 4, qh, i)).collect()
}

#[derive(Default)]
struct State {
    /// The outputs by index, as far as the compositor has described them.
    outputs: HashMap<usize, HdrOutput>,
    /// Indices of the outputs in PQ.
    pq: Vec<usize>,
    /// Outputs whose image description is still to come.
    unanswered: usize,
    configured: bool,
    shown: bool,
}

impl Dispatch<WlOutput, usize> for State {
    fn event(state: &mut Self, _: &WlOutput, event: wl_output::Event, i: &usize, _: &Connection, _: &QueueHandle<Self>) {
        let output = state.outputs.entry(*i).or_default();
        match event {
            wl_output::Event::Name { name } => output.name = name,
            wl_output::Event::Description { description } => output.description = description,
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionV1, usize> for State {
    fn event(
        state: &mut Self,
        description: &WpImageDescriptionV1,
        event: wp_image_description_v1::Event,
        i: &usize,
        _: &Connection,
        qh: &QueueHandle<Self>,
    ) {
        match event {
            wp_image_description_v1::Event::Ready { .. } => {
                description.get_information(qh, *i);
            }
            wp_image_description_v1::Event::Failed { .. } => state.unanswered = state.unanswered.saturating_sub(1),
            _ => {}
        }
    }
}

impl Dispatch<WpImageDescriptionInfoV1, usize> for State {
    fn event(
        state: &mut Self,
        _: &WpImageDescriptionInfoV1,
        event: wp_image_description_info_v1::Event,
        i: &usize,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        use wp_image_description_info_v1::Event;
        let mut luminances = |values: &[u32]| state.outputs.entry(*i).or_default().luminances.extend(values);
        match event {
            Event::TfNamed { tf: WEnum::Value(TransferFunction::St2084Pq) } => state.pq.push(*i),
            Event::Luminances { min_lum, max_lum, reference_lum } => luminances(&[min_lum, max_lum, reference_lum]),
            Event::TargetLuminance { min_lum, max_lum } => luminances(&[min_lum, max_lum]),
            Event::TargetMaxCll { max_cll } => luminances(&[max_cll]),
            Event::TargetMaxFall { max_fall } => luminances(&[max_fall]),
            Event::Done => state.unanswered = state.unanswered.saturating_sub(1),
            _ => {}
        }
    }
}

impl Dispatch<ZwlrLayerSurfaceV1, ()> for State {
    fn event(
        state: &mut Self,
        layer: &ZwlrLayerSurfaceV1,
        event: zwlr_layer_surface_v1::Event,
        (): &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zwlr_layer_surface_v1::Event::Configure { serial, .. } = event {
            layer.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<WlCallback, ()> for State {
    fn event(state: &mut Self, _: &WlCallback, _: wl_callback::Event, (): &(), _: &Connection, _: &QueueHandle<Self>) {
        state.shown = true;
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

delegate_noop!(State: ignore WpColorManagerV1);
delegate_noop!(State: ignore WpColorManagementOutputV1);
delegate_noop!(State: ignore WlShm);
delegate_noop!(State: ignore WlBuffer);
delegate_noop!(State: ignore WlSurface);
delegate_noop!(State: WlCompositor);
delegate_noop!(State: WlRegion);
delegate_noop!(State: WlShmPool);
delegate_noop!(State: ZwlrLayerShellV1);

#[cfg(test)]
mod tests {
    use super::*;

    const BLACK: [f32; 3] = [0.0; 3];

    #[test]
    fn white_at_its_pq_level_is_a_raw_capture() {
        // 594 of 1023 is 203 cd/m², 148 of 255 the nearest in 8 bits.
        for white in [594.0 / 1023.0, 148.0 / 255.0] {
            let Some(Capture::Raw(nits)) = classify([white; 3], BLACK) else { panic!("{white}") };
            assert!((200.0..206.0).contains(&nits), "{nits}");
        }
    }

    #[test]
    fn white_that_stays_white_is_a_converted_capture() {
        assert_eq!(classify([1.0; 3], BLACK), Some(Capture::Converted));
        assert_eq!(classify([0.996, 1.0, 0.992], [0.004, 0.0, 0.0]), Some(Capture::Converted));
    }

    #[test]
    fn a_covered_dot_says_nothing() {
        assert_eq!(classify([0.0; 3], BLACK), None, "black");
        assert_eq!(classify([0.2; 3], BLACK), None, "dark grey");
        assert_eq!(classify([0.58, 0.40, 0.58], BLACK), None, "a colour");
        assert_eq!(classify([0.9; 3], BLACK), None, "brighter than any SDR white");
        // A grey window over the corner looks like PQ white, but stays when the dot turns black.
        assert_eq!(classify([0.58; 3], [0.58; 3]), None, "a grey that is not the dot");
        assert_eq!(classify([1.0; 3], [1.0; 3]), None, "a white that is not the dot");
    }

    /// `cargo test -p laqta-platform-linux -- --ignored --nocapture every_hdr_output`. The dot shows
    /// for a moment in the corner of each HDR output.
    #[test]
    #[ignore = "needs a running sway with an output in HDR mode"]
    fn every_hdr_output_is_measured_and_the_dot_is_gone_after() {
        let conn = WayshotConnection::new().expect("wayshot");
        let started = Instant::now();
        let hdr = hdr_outputs().expect("the compositor describes its outputs");
        println!("{hdr:?} in {:?}", started.elapsed());
        for output in hdr {
            let info = conn.get_all_outputs().iter().find(|o| o.name == output.name).expect("the output");
            let corner = || capture_wayshot::raw_frame(&conn, info, false).expect("a capture").pixel(1, 1);
            let before = corner();
            let started = Instant::now();
            let measured = measure(&conn, &output.name);
            println!("{}: {measured:?} in {:?}", output.name, started.elapsed());
            assert!(matches!(measured, Ok(Capture::Raw(nits)) if (150.0..260.0).contains(&nits)), "{measured:?}");
            // The desktop under the dot may have changed meanwhile, but not to the dot's black.
            assert!(near(before, [0.0; 3]) || !near(corner(), [0.0; 3]), "the dot is still in the capture");
        }
        let started = Instant::now();
        let first = raw_outputs(&conn, true);
        let cold = started.elapsed();
        let started = Instant::now();
        assert_eq!(raw_outputs(&conn, false), first);
        println!("{first:?}: {cold:?}, then {:?} from memory", started.elapsed());
    }

    fn output(name: &str, white: u32) -> HdrOutput {
        HdrOutput { name: name.into(), description: format!("a monitor on {name}"), luminances: vec![0, 1000, white] }
    }

    /// Runs `update` with a measurement that gives `result`, and says which outputs it measured.
    fn updated(known: &mut Vec<Known>, hdr: &[HdrOutput], now: Option<Instant>, sway: bool, result: Option<Capture>) -> Vec<String> {
        let mut measured = Vec::new();
        update(known, hdr.to_vec(), now, sway, |name| {
            measured.push(name.to_owned());
            result.ok_or_else(|| "no dot".into())
        });
        measured
    }

    #[test]
    fn an_output_is_measured_once_for_as_long_as_it_is_described_the_same() {
        let mut known = Vec::new();
        let raw = Some(Capture::Raw(203.0));
        let now = Some(Instant::now());
        assert_eq!(updated(&mut known, &[output("DP-1", 203)], now, false, raw), ["DP-1"]);
        assert!(updated(&mut known, &[output("DP-1", 203)], now, false, raw).is_empty());
        // The desktop's white level changed, then another monitor took the connector.
        assert_eq!(updated(&mut known, &[output("DP-1", 300)], now, false, raw), ["DP-1"]);
        let other = HdrOutput { description: "another monitor".into(), ..output("DP-1", 300) };
        assert_eq!(updated(&mut known, &[other], now, false, raw), ["DP-1"]);
        assert_eq!(known.len(), 1);
        // HDR was switched off and on again.
        assert!(updated(&mut known, &[], now, false, raw).is_empty());
        assert_eq!(updated(&mut known, &[output("DP-1", 300)], now, false, raw), ["DP-1"]);
    }

    #[test]
    fn a_failed_measurement_stands_until_it_is_due_again() {
        let mut known = Vec::new();
        let hdr = [output("DP-1", 203)];
        assert_eq!(updated(&mut known, &hdr, Some(Instant::now()), false, None), ["DP-1"]);
        assert!(updated(&mut known, &hdr, Some(Instant::now()), false, None).is_empty(), "not on every capture");
        assert!(updated(&mut known, &hdr, None, false, None).is_empty());
        let later = Instant::now() + RETRY;
        assert!(updated(&mut known, &hdr, None, false, None).is_empty(), "never where the dot may not show again");
        assert_eq!(updated(&mut known, &hdr, Some(later), false, Some(Capture::Converted)), ["DP-1"]);
        assert!(updated(&mut known, &hdr, Some(later + RETRY), false, None).is_empty(), "a measurement that worked stands");
    }

    #[test]
    fn an_output_that_turns_hdr_while_the_dot_may_not_show_is_measured_later() {
        let mut known = Vec::new();
        let hdr = [output("DP-1", 203)];
        let captures = |known: &[Known]| known.iter().map(|k| k.capture).collect::<Vec<_>>();
        let measured = Some(Capture::Raw(250.0));
        assert!(updated(&mut known, &hdr, None, true, measured).is_empty(), "no dot in a running recording");
        assert_eq!(captures(&known), [Capture::Raw(WLROOTS_WHITE_NITS)]);
        assert_eq!(updated(&mut known, &hdr, Some(Instant::now()), true, measured), ["DP-1"], "at the next capture");
        assert_eq!(captures(&known), [Capture::Raw(250.0)]);
    }

    #[test]
    fn an_unmeasured_output_is_raw_only_on_sway() {
        for (sway, expected) in [(true, Capture::Raw(WLROOTS_WHITE_NITS)), (false, Capture::Converted)] {
            let mut known = Vec::new();
            updated(&mut known, &[output("DP-1", 203)], None, sway, None);
            assert_eq!(known.iter().map(|k| k.capture).collect::<Vec<_>>(), [expected]);
        }
    }
}
