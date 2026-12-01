use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ashpd::desktop::global_shortcuts::{BindShortcutsOptions, ConfigureShortcutsOptions, GlobalShortcuts, NewShortcut, Shortcut};
use ashpd::desktop::{CreateSessionOptions, ResponseError, Session};
use ashpd::zbus::{self, Connection};
use futures_lite::{StreamExt, future};
use laqta_domain::{Action, Key, KeyChord, Modifiers};
use laqta_ports::{AssignedCallback, HotkeyCallback, HotkeyRegistrar, PortError, RejectedCallback, Rejection, RestoredCallback};

/// GlobalShortcuts portal: one session at a time. Shortcut ids come from the action's name
/// (`PrintScreen` → `print-screen`). A missing portal is `Unsupported`.
#[derive(Default)]
pub struct PortalShortcuts {
    /// Sends work to the listener's session. `Some` while a registration is live; dropping the
    /// sender (or sending `Control::Stop`) ends the session.
    control: Mutex<Option<mpsc::Sender<Control>>>,
    /// Whether the last registration was refused. Its listener waits for the portal to come back.
    refused: AtomicBool,
    /// Set by `on_assigned`, before `register` starts the listener.
    assigned: Mutex<Option<AssignedCallback>>,
    /// Set by `on_rejected`: told when the bind fails, or the portal goes away for good, after
    /// `register` returned.
    rejected: Mutex<Option<RejectedCallback>>,
    /// Set by `on_restored`: told when a session is up, also one `register` gave up waiting for.
    restored: Mutex<Option<RestoredCallback>>,
    /// The session that is up, if any, and its bindings.
    serving: Serving,
    /// Counts sessions; ending one moves it on, so a late failure of an old bind is not reported.
    generation: Arc<AtomicU64>,
    /// The bus to use instead of the session bus (tests).
    bus: Option<String>,
    /// The first wait before a lost portal is tried again, instead of `PACE` (tests).
    pace: Option<Duration>,
}

/// A session's id and its bindings.
type Serving = Arc<Mutex<Option<(u64, Vec<(KeyChord, Action)>)>>>;

/// Which session a listener serves. It is current until that session is ended.
#[derive(Clone)]
struct SessionTag {
    generation: Arc<AtomicU64>,
    id: u64,
}

impl SessionTag {
    fn is_current(&self) -> bool {
        self.generation.load(Ordering::SeqCst) == self.id
    }
}

/// How long `register` waits for a session: the app id registration may use up its own budget first.
const READY_WITHIN: Duration = crate::app_id::BUDGET.saturating_add(Duration::from_secs(5));

/// Work for the listener's session, sent from the caller's thread.
enum Control {
    /// Ends the session.
    Stop,
    /// Opens the desktop's shortcut settings and sends the result to the reply channel.
    Configure(mpsc::Sender<Result<(), PortError>>),
}

impl PortalShortcuts {
    fn take_control(&self) -> Option<mpsc::Sender<Control>> {
        self.generation.fetch_add(1, Ordering::SeqCst);
        self.control.lock().ok().and_then(|mut control| control.take())
    }

    fn tag(&self) -> SessionTag {
        SessionTag { generation: self.generation.clone(), id: self.generation.load(Ordering::SeqCst) }
    }
}

impl HotkeyRegistrar for PortalShortcuts {
    fn register(&self, bindings: &[(KeyChord, Action)], on_fire: HotkeyCallback) -> Vec<(KeyChord, Result<(), PortError>)> {
        let all = |r: Result<(), PortError>| bindings.iter().map(|(c, _)| (*c, r.clone())).collect::<Vec<_>>();
        let (ready_tx, ready_rx) = mpsc::channel();
        if self.refused.swap(false, Ordering::SeqCst) {
            self.unregister_all();
        }
        {
            let Ok(mut control) = self.control.lock() else {
                return all(Err(PortError::Failed("hotkey state is poisoned".into())));
            };
            if control.is_some() {
                return all(Err(PortError::Failed("hotkeys already registered".into())));
            }
            let (control_tx, control_rx) = mpsc::channel();
            let on_assigned = self.assigned.lock().ok().and_then(|assigned| assigned.clone());
            let on_rejected = self.rejected.lock().ok().and_then(|rejected| rejected.clone());
            let on_restored = self.restored.lock().ok().and_then(|restored| restored.clone());
            let callbacks = Callbacks { on_assigned, on_rejected, on_restored, serving: self.serving.clone(), session: self.tag() };
            let at = Desk { bus: self.bus.clone(), pace: self.pace.unwrap_or(PACE) };
            let bindings = bindings.to_vec();
            let spawned = thread::Builder::new().name("laqta-shortcuts".into()).spawn(move || {
                async_io::block_on(listen(at, bindings, on_fire, callbacks, ready_tx, control_rx));
            });
            if let Err(e) = spawned {
                return all(Err(PortError::Failed(e.to_string())));
            }
            *control = Some(control_tx);
        }
        match ready_rx.recv_timeout(READY_WITHIN) {
            Ok(Ok(())) => all(Ok(())),
            Ok(Err(e)) => {
                // The listener stays for a portal that comes up later; the next registration replaces it.
                self.refused.store(true, Ordering::SeqCst);
                all(Err(e))
            }
            Err(_) => {
                all(Err(PortError::Unsupported(format!("GlobalShortcuts portal did not answer within {} s", READY_WITHIN.as_secs()))))
            }
        }
    }

    fn unregister_all(&self) {
        if let Some(tx) = self.take_control() {
            let _ = tx.send(Control::Stop);
        }
    }

    fn on_assigned(&self, assigned: AssignedCallback) {
        if let Ok(mut slot) = self.assigned.lock() {
            *slot = Some(assigned);
        }
    }

    fn on_rejected(&self, rejected: RejectedCallback) {
        if let Ok(mut slot) = self.rejected.lock() {
            *slot = Some(rejected);
        }
    }

    fn serves(&self, bindings: &[(KeyChord, Action)]) -> bool {
        let serving = self.serving.lock().unwrap_or_else(|e| e.into_inner());
        serving.as_ref().is_some_and(|(id, served)| *id == self.tag().id && served == bindings)
    }

    fn on_restored(&self, restored: RestoredCallback) {
        if let Ok(mut slot) = self.restored.lock() {
            *slot = Some(restored);
        }
    }

    fn configure(&self) -> Result<(), PortError> {
        let control = self.control.lock().map_err(|_| PortError::Failed("hotkey state is poisoned".into()))?.clone();
        let Some(control) = control else {
            return Err(PortError::Unsupported("no shortcut session is running".into()));
        };
        let (reply_tx, reply_rx) = mpsc::channel();
        if control.send(Control::Configure(reply_tx)).is_err() {
            return Err(PortError::Unsupported("no shortcut session is running".into()));
        }
        match reply_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(result) => result,
            Err(mpsc::RecvTimeoutError::Timeout) => Err(PortError::Unsupported("GlobalShortcuts portal did not answer within 5 s".into())),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(PortError::Unsupported("no shortcut session is running".into())),
        }
    }
}

/// What a session tells the app besides activations.
struct Callbacks {
    on_assigned: Option<AssignedCallback>,
    on_rejected: Option<RejectedCallback>,
    on_restored: Option<RestoredCallback>,
    serving: Serving,
    session: SessionTag,
}

impl Callbacks {
    /// A session for `bindings` is up.
    fn up(&self, bindings: &[(KeyChord, Action)]) {
        {
            let mut serving = self.serving.lock().unwrap_or_else(|e| e.into_inner());
            if !self.session.is_current() {
                return;
            }
            *serving = Some((self.session.id, bindings.to_vec()));
        }
        if let Some(on_restored) = &self.on_restored {
            on_restored();
        }
    }

    /// This listener's session is over. One that followed it keeps its own mark.
    fn down(&self) {
        let mut serving = self.serving.lock().unwrap_or_else(|e| e.into_inner());
        serving.take_if(|(id, _)| *id == self.session.id);
    }

    /// Reports the keys the desktop assigned. Those of a session already ended are dropped: they
    /// would replace the keys of the registration that followed it.
    fn assign(&self, keys: Vec<(KeyChord, String)>) {
        if let Some(on_assigned) = &self.on_assigned
            && self.session.is_current()
        {
            on_assigned(keys);
        }
    }

    /// Takes back the "registered" that `register` reported. A session already ended (a newer
    /// registration may be live) has nothing to take back.
    fn reject(&self, bindings: &[(KeyChord, Action)], why: &str) {
        if let Some(on_rejected) = &self.on_rejected
            && self.session.is_current()
        {
            let chords = bindings.iter().map(|(chord, _)| *chord).collect();
            let session = self.session.clone();
            on_rejected(Rejection::new(chords, why.to_owned(), move || session.is_current()));
        }
    }
}

/// Where the portal is reached, and how soon it is tried again.
struct Desk {
    bus: Option<String>,
    pace: Duration,
}

impl Desk {
    async fn connect(&self) -> zbus::Result<Connection> {
        match self.bus.as_deref() {
            Some(address) => zbus::connection::Builder::address(address).build().await,
            None => Connection::session().await,
        }
    }
}

/// An open session and the portal it belongs to.
struct Live {
    /// The portal process that has the session.
    owner: Option<String>,
    /// The desktop's own part of the portal, which watches the keys: its bus names and processes.
    backends: Vec<(String, String)>,
    portal: GlobalShortcuts,
    session: Session<GlobalShortcuts>,
}

/// Opens a session on a connection of its own. The portal settles a connection's app id on its first
/// call and keeps it, so on a shared connection one failed registration would refuse every later try.
async fn open(desk: &Desk) -> Result<Live, PortError> {
    let unsupported = |what: &str, e: &dyn std::fmt::Display| PortError::Unsupported(format!("{what}: {e}"));
    // The entry the portal looks the id up by may have been removed while Laqta runs.
    if desk.bus.is_none()
        && let Ok(exe) = std::env::current_exe()
    {
        crate::app_id::ensure_installed(&exe);
    }
    let connection = desk.connect().await.map_err(|e| unsupported("GlobalShortcuts portal", &e))?;
    crate::app_id::register_on(connection.clone()).await;
    let portal = GlobalShortcuts::with_connection(connection).await.map_err(|e| unsupported("GlobalShortcuts portal", &e))?;
    let mut owner = owner_of(&portal).await;
    let session = portal.create_session(CreateSessionOptions::default()).await.map_err(|e| unsupported("GlobalShortcuts session", &e))?;
    if owner.is_none() {
        // Making the session started it.
        owner = owner_of(&portal).await;
    }
    // Asked for once the session is open, as that starts them.
    let backends = backends_of(portal.connection()).await.unwrap_or_else(|e| {
        tracing::warn!("GlobalShortcuts: a restart of the desktop's part of the portal will not be noticed: {e}");
        Vec::new()
    });
    Ok(Live { owner, backends, portal, session })
}

const BACKENDS: &str = "org.freedesktop.impl.portal.desktop";

/// How long a backend gets to say what it serves.
const ANSWERS_WITHIN: Duration = Duration::from_secs(1);

/// The backend that serves shortcuts, with the process behind it: the first the desktop prefers.
/// Where that can't be told, every running one that does. One too slow to answer is among them.
async fn backends_of(connection: &Connection) -> zbus::Result<Vec<(String, String)>> {
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    let running = bus.list_names().await?.into_iter().map(|name| name.to_string());
    let running = running.filter_map(|name| Some((name.strip_prefix(&format!("{BACKENDS}."))?.to_owned(), name))).collect();
    let mut backends = Vec::new();
    for (preferred, name) in in_order(running, &preferred_backends()) {
        let Ok(bus_name) = zbus::names::BusName::try_from(name.as_str()) else { continue };
        let object = zbus::fdo::IntrospectableProxy::builder(connection)
            .destination(bus_name.clone())
            .path("/org/freedesktop/portal/desktop")
            .build()
            .await?;
        let answer = async { Some(object.introspect().await.is_ok_and(|xml| xml.contains(SHORTCUTS))) };
        let slow = async {
            async_io::Timer::after(ANSWERS_WITHIN).await;
            None
        };
        let serves = future::or(answer, slow).await;
        if serves.is_none() {
            tracing::info!("{name} did not say within {} s whether it serves shortcuts", ANSWERS_WITHIN.as_secs());
        }
        if serves != Some(false)
            && let Ok(owner) = bus.get_name_owner(bus_name).await
        {
            backends.push((name, owner.to_string()));
            if preferred && serves.is_some() {
                break;
            }
        }
    }
    Ok(backends)
}

const SHORTCUTS: &str = "org.freedesktop.impl.portal.GlobalShortcuts";

/// Puts the `(name, bus name)` pairs the desktop prefers first, in its order, and says which those are.
fn in_order(mut running: Vec<(String, String)>, preferred: &[String]) -> Vec<(bool, String)> {
    let place = |name: &String| preferred.iter().position(|p| p == name).unwrap_or(preferred.len());
    running.sort_by_key(|(name, _)| place(name));
    running.into_iter().map(|(name, bus_name)| (place(&name) < preferred.len(), bus_name)).collect()
}

/// The backends the desktop's portal configuration names for shortcuts, in order.
fn preferred_backends() -> Vec<String> {
    let var = |name: &str, default: &str| std::env::var(name).ok().filter(|v| !v.is_empty()).unwrap_or_else(|| default.to_owned());
    let mut dirs = vec![crate::autostart::xdg_dir("XDG_CONFIG_HOME", ".config")];
    dirs.extend(std::env::split_paths(&var("XDG_CONFIG_DIRS", "/etc/xdg")));
    dirs.push("/etc".into());
    dirs.push(crate::autostart::xdg_dir("XDG_DATA_HOME", ".local/share"));
    dirs.extend(std::env::split_paths(&var("XDG_DATA_DIRS", "/usr/local/share:/usr/share")));
    let desktops = var("XDG_CURRENT_DESKTOP", "").to_ascii_lowercase();
    let files = desktops.split(':').filter(|d| !d.is_empty()).map(|d| format!("{d}-portals.conf")).chain(["portals.conf".to_owned()]);
    let files: Vec<String> = files.collect();
    dirs.iter()
        .flat_map(|dir| files.iter().map(move |file| dir.join("xdg-desktop-portal").join(file)))
        .find_map(|path| std::fs::read_to_string(path).ok())
        .map(|config| preferred_in(&config))
        .unwrap_or_default()
}

/// The backends a portal configuration file names for shortcuts.
fn preferred_in(config: &str) -> Vec<String> {
    let value = |key: &str| config.lines().find_map(|line| line.split_once('=').filter(|(k, _)| k.trim() == key).map(|(_, v)| v));
    let names = value(SHORTCUTS).or_else(|| value("default")).unwrap_or_default();
    names.split(';').map(str::trim).filter(|name| !name.is_empty() && !["*", "none"].contains(name)).map(str::to_owned).collect()
}

/// Returns once one of the session's backends is gone or replaced: it took the shortcuts with it,
/// while the portal in front of it lives on.
async fn backend_lost(live: &Live) -> zbus::Result<()> {
    let connection = live.portal.connection();
    let rule = format!(
        "type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',arg0namespace='{BACKENDS}'"
    );
    let mut changes = zbus::MessageStream::for_match_rule(rule.as_str(), connection, None).await?;
    let bus = zbus::fdo::DBusProxy::new(connection).await?;
    loop {
        for (name, owner) in &live.backends {
            let now = bus.get_name_owner(zbus::names::BusName::try_from(name.as_str())?).await;
            if !now.is_ok_and(|now| now.as_str() == owner) {
                return Ok(());
            }
        }
        if changes.next().await.is_none() {
            return Ok(());
        }
    }
}

/// The bus name of the process that serves the portal now.
async fn owner_of(portal: &GlobalShortcuts) -> Option<String> {
    let bus = zbus::fdo::DBusProxy::new(portal.connection()).await.ok()?;
    bus.get_name_owner(portal.destination().to_owned()).await.ok().map(|owner| owner.to_string())
}

/// The first wait before a portal that went away is tried again.
const PACE: Duration = Duration::from_millis(500);

/// How many times the first wait each try to reach a portal that went away waits.
const REOPEN_AFTER: [u32; 5] = [1, 2, 4, 10, 30];

async fn reopen(desk: &Desk) -> Result<Live, PortError> {
    let mut last = PortError::Unsupported("GlobalShortcuts portal is gone".into());
    for times in REOPEN_AFTER {
        async_io::Timer::after(desk.pace * times).await;
        // A portal that has its name and never answers is a failed try.
        let hung = async {
            async_io::Timer::after(READY_WITHIN).await;
            Err(PortError::Unsupported(format!("GlobalShortcuts portal did not answer within {} s", READY_WITHIN.as_secs())))
        };
        match future::or(open(desk), hung).await {
            Ok(live) => return Ok(live),
            Err(e) => last = e,
        }
    }
    Err(last)
}

/// A portal that lasted this long is not one that the shortcuts crash.
const STABLE_AFTER: Duration = Duration::from_secs(60);

/// How many portals in a row may go down soon after they came up.
const QUICK_LOSSES: u32 = 5;

/// Counts portals that went down soon after they came up.
struct Losses {
    up_since: Instant,
    quick: u32,
}

impl Losses {
    /// Counts one more. Returns how many times the first wait to hold off before the next try, or
    /// `None` once it is time to stop trying.
    fn another(&mut self) -> Option<u32> {
        self.quick = if self.up_since.elapsed() < STABLE_AFTER { self.quick + 1 } else { 0 };
        match self.quick {
            0 | 1 => Some(0),
            quick if quick <= QUICK_LOSSES => Some(1 << quick),
            _ => None,
        }
    }
}

/// Changes of the processes that have the portal's name and its backends' names.
type Changes = futures_lite::stream::Or<zbus::MessageStream, zbus::MessageStream>;

async fn portal_changes(desk: &Desk) -> Option<Changes> {
    let watch = async {
        let connection = desk.connect().await?;
        let rule = |names: &str| {
            format!("type='signal',sender='org.freedesktop.DBus',interface='org.freedesktop.DBus',member='NameOwnerChanged',{names}")
        };
        let portal = rule("arg0='org.freedesktop.portal.Desktop'");
        let backends = rule(&format!("arg0namespace='{BACKENDS}'"));
        let portal = zbus::MessageStream::for_match_rule(portal.as_str(), &connection, None).await?;
        let backends = zbus::MessageStream::for_match_rule(backends.as_str(), &connection, None).await?;
        zbus::Result::Ok(futures_lite::stream::or(portal, backends))
    };
    watch.await.inspect_err(|e| tracing::warn!("GlobalShortcuts: a portal that comes back late will not be noticed: {e}")).ok()
}

/// Returns true once a process takes one of the names, and the ones that take others within `burst` of
/// it; false when that can't be told any more.
async fn portal_returns(changes: &mut Option<Changes>, burst: Duration) -> bool {
    let Some(changes) = changes else { return false };
    loop {
        let Some(Ok(change)) = changes.next().await else { return false };
        if change.body().deserialize::<(String, String, String)>().is_ok_and(|(_, _, owner)| !owner.is_empty()) {
            break;
        }
    }
    let others = async { while changes.next().await.is_some() {} };
    future::or(others, async {
        async_io::Timer::after(burst).await;
    })
    .await;
    true
}

/// Returns once the portal's process is gone or replaced; its sessions end with it, with no signal.
async fn portal_lost(live: &Live) {
    match live.portal.receive_owner_changed().await {
        Ok(mut owners) => {
            // It may have gone before the subscription.
            let now = owner_of(&live.portal).await;
            if now.is_some() && now == live.owner {
                owners.next().await;
            }
        }
        Err(e) => {
            tracing::warn!("GlobalShortcuts: a portal restart will not be noticed: {e}");
            future::pending::<()>().await;
        }
    }
}

/// One GlobalShortcuts session: binds the shortcuts and forwards activations until a stop, then
/// closes the session. `ready` reports whether the portal exists and accepted the session.
async fn listen(
    desk: Desk,
    bindings: Vec<(KeyChord, Action)>,
    on_fire: HotkeyCallback,
    callbacks: Callbacks,
    ready: mpsc::Sender<Result<(), PortError>>,
    control: mpsc::Receiver<Control>,
) {
    // `None` until the first session is open.
    let live: RefCell<Option<Rc<Live>>> = RefCell::new(None);
    let ids = binding_ids(&bindings);
    let shortcuts: Vec<NewShortcut> = bindings
        .iter()
        .zip(&ids)
        .map(|((c, a), id)| NewShortcut::new(id.as_str(), a.label()).preferred_trigger(trigger(*c).as_deref()))
        .collect();
    // Serves one session after another: a portal that restarts gets a new one.
    let serving = async {
        let mut losses = Losses { up_since: Instant::now(), quick: 0 };
        let mut retried = false;
        // Watched before each try, so a portal that comes up between two looks is seen.
        let mut changes = portal_changes(&desk).await;
        let mut next = match open(&desk).await {
            Ok(first) => {
                // The portal is present: report success now; binding may show a dialog.
                let _ = ready.send(Ok(()));
                first
            }
            Err(e) => {
                let _ = ready.send(Err(e));
                if !portal_returns(&mut changes, desk.pace).await {
                    return;
                }
                let Some(late) = open_again(&desk, &bindings, &callbacks, &mut losses, &mut changes).await else { return };
                late
            }
        };
        loop {
            losses.up_since = Instant::now();
            let now = Rc::new(next);
            *live.borrow_mut() = Some(now.clone());
            callbacks.up(&bindings);
            let mut lost = std::pin::pin!(async {
                future::or(portal_lost(&now), async {
                    if let Err(e) = backend_lost(&now).await {
                        tracing::warn!("GlobalShortcuts: a desktop portal restart may not be noticed: {e}");
                        future::pending::<()>().await;
                    }
                })
                .await;
                Served::Lost
            });
            let served = async {
                match serve(&now.portal, &now.session, &shortcuts, &bindings, &ids, &on_fire, &callbacks).await {
                    Ok(()) => Served::Ended,
                    Err(e) => Served::Refused(e),
                }
            };
            let mut outcome = future::or(lost.as_mut(), served).await;
            // A portal that goes away fails a pending bind too, and the bus may report that first.
            if matches!(&outcome, Served::Refused(e) if !cancelled(e)) {
                let refused = async {
                    async_io::Timer::after(LOSS_FOLLOWS_WITHIN).await;
                    outcome
                };
                outcome = future::or(lost, refused).await;
            }
            match outcome {
                Served::Lost => retried = false,
                Served::Ended => return,
                // "Something else happened": a backend that was not ready, perhaps. Once more, then.
                Served::Refused(ashpd::Error::Response(ResponseError::Other)) if !retried => retried = true,
                Served::Refused(e) => {
                    // `register` already said yes (the bind can wait on a dialog): take it back.
                    tracing::warn!("GlobalShortcuts bind failed: {e}");
                    callbacks.down();
                    callbacks.reject(&bindings, &format!("the desktop did not bind the shortcuts: {e}"));
                    return;
                }
            }
            tracing::warn!("the desktop portal went away; registering the shortcuts again");
            callbacks.down();
            changes = portal_changes(&desk).await;
            let Some(new) = open_again(&desk, &bindings, &callbacks, &mut losses, &mut changes).await else { return };
            next = new;
        }
    };
    // Ending the control loop (a stop) cancels the serving future, so it also interrupts a pending bind dialog.
    future::or(serving, control_loop(&live, control)).await;
    callbacks.down();
    let Some(last) = live.borrow().clone() else { return };
    // Bounded, as the portal may hang; the session ends with the connection anyway.
    let close = async {
        if let Err(e) = last.session.close().await {
            tracing::warn!("GlobalShortcuts close failed: {e}");
        }
    };
    future::or(close, async {
        async_io::Timer::after(Duration::from_secs(2)).await;
    })
    .await;
}

/// Opens a session with a portal that went away, now or whenever it comes back. `None` once there is
/// no more point in trying.
async fn open_again(
    desk: &Desk,
    bindings: &[(KeyChord, Action)],
    callbacks: &Callbacks,
    losses: &mut Losses,
    changes: &mut Option<Changes>,
) -> Option<Live> {
    loop {
        let Some(times) = losses.another() else {
            tracing::warn!("shortcuts lost: the desktop portal keeps going down");
            callbacks.reject(bindings, "the desktop portal keeps going down");
            return None;
        };
        async_io::Timer::after(desk.pace * times).await;
        match reopen(desk).await {
            Ok(new) => return Some(new),
            Err(e) => {
                tracing::warn!("shortcuts lost until the desktop portal is back: {e}");
                callbacks.reject(bindings, &format!("the desktop portal went away and did not come back: {e}"));
            }
        }
        losses.up_since = Instant::now();
        if !portal_returns(changes, desk.pace).await {
            return None;
        }
    }
}

/// Whether the user turned the shortcuts down.
fn cancelled(e: &ashpd::Error) -> bool {
    matches!(e, ashpd::Error::Response(ResponseError::Cancelled))
}

/// How serving one session ended.
enum Served {
    /// The portal's process is gone.
    Lost,
    /// The signal streams ended.
    Ended,
    /// The bind failed.
    Refused(ashpd::Error),
}

/// How long after a failed bind the loss of the portal is still taken as its cause.
const LOSS_FOLLOWS_WITHIN: Duration = Duration::from_secs(1);

/// Binds the shortcuts, then forwards each activation to `on_fire`, and each change of the keys
/// the desktop assigned to `on_assigned`, until both streams end.
async fn serve(
    portal: &GlobalShortcuts,
    session: &Session<GlobalShortcuts>,
    shortcuts: &[NewShortcut],
    bindings: &[(KeyChord, Action)],
    ids: &[String],
    on_fire: &HotkeyCallback,
    callbacks: &Callbacks,
) -> ashpd::Result<()> {
    let on_assigned = callbacks.on_assigned.as_ref();
    // Subscribe before binding, so an activation or a key change that lands right after the bind
    // isn't missed.
    let activated = portal.receive_activated().await;
    let changed = match on_assigned {
        Some(_) => Some(portal.receive_shortcuts_changed().await),
        None => None,
    };
    match portal.bind_shortcuts(session, shortcuts, None, BindShortcutsOptions::default()).await.map(|r| r.response()) {
        Ok(Ok(response)) => {
            tracing::info!("GlobalShortcuts bound");
            callbacks.assign(assigned(ids, bindings, pairs(response.shortcuts())));
        }
        Ok(Err(e)) | Err(e) => return Err(e),
    }
    let activations = async {
        let Ok(mut stream) = activated else {
            tracing::warn!("GlobalShortcuts: no activation stream");
            return;
        };
        while let Some(activated) = stream.next().await {
            if let Some(index) = ids.iter().position(|id| id == activated.shortcut_id()) {
                on_fire(bindings[index].0);
            }
        }
    };
    let changes = async {
        let Some(changed) = changed else { return };
        let Ok(mut stream) = changed else {
            tracing::warn!("GlobalShortcuts: no shortcut-change stream");
            return;
        };
        while let Some(signal) = stream.next().await {
            let keys = changed_keys(ids, bindings, pairs(signal.shortcuts()));
            if !keys.is_empty() {
                callbacks.assign(keys);
            }
        }
    };
    future::zip(activations, changes).await;
    Ok(())
}

/// Serves the listener's control messages: opens the desktop's shortcut settings on `Configure`,
/// and returns on `Stop` or once every sender is gone.
async fn control_loop(live: &RefCell<Option<Rc<Live>>>, mut inbox: mpsc::Receiver<Control>) {
    loop {
        // The blocking receive runs off the executor; the receiver comes back with the message.
        let (next, back) = blocking::unblock(move || {
            let next = inbox.recv();
            (next, inbox)
        })
        .await;
        inbox = back;
        match next {
            Ok(Control::Configure(reply)) => {
                // Bounded, so a portal that never answers can't keep a Stop from being read.
                let Some(now) = live.borrow().clone() else {
                    let _ = reply.send(Err(PortError::Unsupported("no shortcut session is running".into())));
                    continue;
                };
                let configure = async {
                    now.portal
                        .configure_shortcuts(&now.session, None, ConfigureShortcutsOptions::default())
                        .await
                        .map_err(|e| PortError::Failed(format!("GlobalShortcuts configure: {e}")))
                };
                let timeout = async {
                    async_io::Timer::after(Duration::from_secs(5)).await;
                    Err(PortError::Unsupported("GlobalShortcuts portal did not answer within 5 s".into()))
                };
                let _ = reply.send(future::or(configure, timeout).await);
            }
            Ok(Control::Stop) | Err(_) => return,
        }
    }
}

/// The `(id, key text)` pairs of a portal response's shortcuts.
fn pairs(shortcuts: &[Shortcut]) -> Vec<(String, String)> {
    shortcuts.iter().map(|s| (s.id().to_owned(), s.trigger_description().to_owned())).collect()
}

/// Each binding's key from the portal's list: None for a binding the list leaves out. Ids that
/// match no binding are dropped.
fn listed_keys(
    ids: &[String],
    bindings: &[(KeyChord, Action)],
    shortcuts: impl IntoIterator<Item = (String, String)>,
) -> Vec<(KeyChord, Option<String>)> {
    let mut keys = vec![None; bindings.len()];
    for (id, key) in shortcuts {
        if let Some(index) = ids.iter().position(|known| *known == id) {
            keys[index] = Some(key);
        }
    }
    bindings.iter().zip(keys).map(|((chord, _), key)| (*chord, key)).collect()
}

/// The keys from a bind response: every binding, with "" where the desktop gave none.
fn assigned(
    ids: &[String],
    bindings: &[(KeyChord, Action)],
    shortcuts: impl IntoIterator<Item = (String, String)>,
) -> Vec<(KeyChord, String)> {
    listed_keys(ids, bindings, shortcuts).into_iter().map(|(chord, key)| (chord, key.unwrap_or_default())).collect()
}

/// The keys from a changed signal: only the shortcuts it lists.
fn changed_keys(
    ids: &[String],
    bindings: &[(KeyChord, Action)],
    shortcuts: impl IntoIterator<Item = (String, String)>,
) -> Vec<(KeyChord, String)> {
    listed_keys(ids, bindings, shortcuts).into_iter().filter_map(|(chord, key)| key.map(|key| (chord, key))).collect()
}

/// One portal id per binding, in order. The first binding of an action keeps the action's plain id,
/// so triggers the user already set in the desktop's settings still apply. A later binding of the
/// same action (another workflow on another chord) gets `-2`, `-3`, …, so its activation is told
/// apart from the first.
fn binding_ids(bindings: &[(KeyChord, Action)]) -> Vec<String> {
    let mut ids = Vec::with_capacity(bindings.len());
    for (index, (_, action)) in bindings.iter().enumerate() {
        let earlier = bindings[..index].iter().filter(|(_, a)| a == action).count();
        let id = shortcut_id(*action);
        ids.push(if earlier == 0 { id } else { format!("{id}-{}", earlier + 1) });
    }
    ids
}

/// The shortcut id: the variant name in kebab case (`RectangleRegion` → `rectangle-region`).
fn shortcut_id(action: Action) -> String {
    let name = format!("{action:?}");
    let mut id = String::with_capacity(name.len() + 8);
    for (i, c) in name.char_indices() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                id.push('-');
            }
            id.push(c.to_ascii_lowercase());
        } else {
            id.push(c);
        }
    }
    id
}

/// The XDG preferred trigger, e.g. `CTRL+SHIFT+Print`: modifiers in the order CTRL, ALT, SHIFT,
/// LOGO, then the XKB keysym. None when the key has no keysym name.
fn trigger(chord: KeyChord) -> Option<String> {
    let key = keysym(chord.key)?;
    let mut out = String::new();
    for (modifier, name) in [(Modifiers::CTRL, "CTRL"), (Modifiers::ALT, "ALT"), (Modifiers::SHIFT, "SHIFT"), (Modifiers::SUPER, "LOGO")] {
        if chord.modifiers.contains(modifier) {
            out.push_str(name);
            out.push('+');
        }
    }
    out.push_str(&key);
    Some(out)
}

/// The XKB keysym name of a key.
fn keysym(key: Key) -> Option<String> {
    let name = key.name();
    if let [letter] = name.as_bytes()
        && letter.is_ascii_alphabetic()
    {
        return Some(name.to_ascii_lowercase());
    }
    let xkb = match key {
        Key::PrintScreen => "Print",
        Key::Pause => "Pause",
        Key::ScrollLock => "Scroll_Lock",
        Key::Insert => "Insert",
        Key::Delete => "Delete",
        Key::Home => "Home",
        Key::End => "End",
        Key::PageUp => "Prior",
        Key::PageDown => "Next",
        Key::Left => "Left",
        Key::Right => "Right",
        Key::Up => "Up",
        Key::Down => "Down",
        Key::Space => "space",
        Key::Enter => "Return",
        Key::Escape => "Escape",
        Key::Tab => "Tab",
        Key::Backspace => "BackSpace",
        Key::Numpad0 => "KP_0",
        Key::Numpad1 => "KP_1",
        Key::Numpad2 => "KP_2",
        Key::Numpad3 => "KP_3",
        Key::Numpad4 => "KP_4",
        Key::Numpad5 => "KP_5",
        Key::Numpad6 => "KP_6",
        Key::Numpad7 => "KP_7",
        Key::Numpad8 => "KP_8",
        Key::Numpad9 => "KP_9",
        Key::NumpadAdd => "KP_Add",
        Key::NumpadSubtract => "KP_Subtract",
        Key::NumpadMultiply => "KP_Multiply",
        Key::NumpadDivide => "KP_Divide",
        Key::NumpadDecimal => "KP_Decimal",
        Key::Minus => "minus",
        Key::Equal => "equal",
        Key::Comma => "comma",
        Key::Period => "period",
        Key::Slash => "slash",
        Key::Backslash => "backslash",
        Key::Semicolon => "semicolon",
        Key::Quote => "apostrophe",
        Key::BracketLeft => "bracketleft",
        Key::BracketRight => "bracketright",
        Key::Backquote => "grave",
        Key::VolumeUp => "XF86AudioRaiseVolume",
        Key::VolumeDown => "XF86AudioLowerVolume",
        Key::VolumeMute => "XF86AudioMute",
        Key::MediaPlayPause => "XF86AudioPlay",
        Key::MediaNext => "XF86AudioNext",
        Key::MediaPrev => "XF86AudioPrev",
        Key::MediaStop => "XF86AudioStop",
        Key::LaunchMail => "XF86Mail",
        // As on X11: Windows' launch keys are My Computer and Calculator.
        Key::LaunchApp1 => "XF86MyComputer",
        Key::LaunchApp2 | Key::Calculator => "XF86Calculator",
        // Digits and F-keys: their canonical names are the keysym names.
        _ => {
            let plain = name.bytes().all(|b| b.is_ascii_digit()) || (name.starts_with('F') && name.len() <= 3);
            return plain.then(|| name.to_owned());
        }
    };
    Some(xkb.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> KeyChord {
        text.parse().expect("test chord parses")
    }

    /// Ending a session (before the next registration) makes its tag stale, so a bind of it that
    /// fails late is not reported against the registration that replaced it.
    #[test]
    fn an_ended_session_no_longer_reports_a_failed_bind() {
        let portal = PortalShortcuts::default();
        let old = portal.tag();
        assert!(old.is_current());
        portal.unregister_all();
        let new = portal.tag();
        assert!(!old.is_current());
        assert!(new.is_current());
    }

    /// Keys that arrive late for an ended session don't replace those of the next registration.
    #[test]
    fn an_ended_session_no_longer_reports_keys() {
        let portal = PortalShortcuts::default();
        let reports = Arc::new(Mutex::new(Vec::new()));
        let seen = reports.clone();
        let on_assigned: AssignedCallback = Arc::new(move |keys| seen.lock().expect("reports").extend(keys));
        let callbacks = Callbacks {
            on_assigned: Some(on_assigned),
            on_rejected: None,
            on_restored: None,
            serving: Serving::default(),
            session: portal.tag(),
        };
        callbacks.assign(vec![(chord("Ctrl+1"), "Ctrl+1".to_owned())]);
        portal.unregister_all();
        callbacks.assign(vec![(chord("Ctrl+1"), "Old".to_owned())]);
        assert_eq!(*reports.lock().expect("reports"), [(chord("Ctrl+1"), "Ctrl+1".to_owned())]);
    }

    #[test]
    fn ids_are_kebab_case_variant_names() {
        assert_eq!(shortcut_id(Action::PrintScreen), "print-screen");
        assert_eq!(shortcut_id(Action::RectangleRegion), "rectangle-region");
        assert_eq!(shortcut_id(Action::OpenScreenshotsFolder), "open-screenshots-folder");
        assert_eq!(shortcut_id(Action::QrCodeScanRegion), "qr-code-scan-region");
    }

    #[test]
    fn triggers_use_xdg_modifiers_and_keysyms() {
        assert_eq!(trigger(chord("Ctrl+Shift+PrintScreen")).as_deref(), Some("CTRL+SHIFT+Print"));
        assert_eq!(trigger(chord("Alt+Super+A")).as_deref(), Some("ALT+LOGO+a"));
        assert_eq!(trigger(chord("Ctrl+1")).as_deref(), Some("CTRL+1"));
        assert_eq!(trigger(chord("F5")).as_deref(), Some("F5"));
        assert_eq!(trigger(chord("Ctrl+PageUp")).as_deref(), Some("CTRL+Prior"));
        assert_eq!(trigger(chord("Shift+Numpad5")).as_deref(), Some("SHIFT+KP_5"));
        assert_eq!(trigger(chord("Ctrl+Quote")).as_deref(), Some("CTRL+apostrophe"));
    }

    /// Two workflows on the same action each get their own portal id, and the first keeps the
    /// plain one.
    #[test]
    fn same_action_bindings_get_distinct_ids() {
        use laqta_domain::{Key, KeyChord, Modifiers};
        let chord = |key| KeyChord { modifiers: Modifiers::CTRL, key };
        let bindings = [
            (chord(Key::F1), Action::RectangleRegion),
            (chord(Key::F2), Action::PrintScreen),
            (chord(Key::F3), Action::RectangleRegion),
            (chord(Key::F4), Action::RectangleRegion),
        ];
        assert_eq!(binding_ids(&bindings), ["rectangle-region", "print-screen", "rectangle-region-2", "rectangle-region-3"]);
    }

    /// A bind response gives every binding a key: the ones it lists, and "" for the rest. Ids
    /// that match no binding are dropped.
    #[test]
    fn assigned_covers_every_binding_and_drops_unknown_ids() {
        let bindings = [
            (chord("Ctrl+1"), Action::PrintScreen),
            (chord("Ctrl+2"), Action::RectangleRegion),
            (chord("Ctrl+3"), Action::RectangleRegion),
        ];
        let ids = binding_ids(&bindings);
        let reported = assigned(
            &ids,
            &bindings,
            [("rectangle-region-2".to_owned(), "Meta+Shift+S".to_owned()), ("unknown".to_owned(), "Meta+X".to_owned())],
        );
        assert_eq!(
            reported,
            [(chord("Ctrl+1"), String::new()), (chord("Ctrl+2"), String::new()), (chord("Ctrl+3"), "Meta+Shift+S".to_owned())]
        );
    }

    /// A changed signal reports only the shortcuts it lists.
    #[test]
    fn changed_keys_report_only_listed_shortcuts() {
        let bindings = [(chord("Ctrl+1"), Action::PrintScreen), (chord("Ctrl+2"), Action::RectangleRegion)];
        let ids = binding_ids(&bindings);
        assert!(changed_keys(&ids, &bindings, Vec::<(String, String)>::new()).is_empty());
        let reported = changed_keys(&ids, &bindings, [("rectangle-region".to_owned(), "Print".to_owned())]);
        assert_eq!(reported, [(chord("Ctrl+2"), "Print".to_owned())]);
    }
}

/// Registration against a portal played by the test, on a bus of its own.
#[cfg(test)]
mod portal_tests {
    use std::collections::{HashMap, HashSet};
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    use ashpd::zbus::{Message, MessageStream, ObjectPath, OwnedVariant, Variant, message};

    use super::*;

    const CONFIG: &str = r#"<busconfig><type>session</type><listen>unix:tmpdir=/tmp</listen><policy context="default">
        <allow send_destination="*"/><allow receive_sender="*"/><allow own="*"/></policy></busconfig>"#;

    /// A private `dbus-daemon` that can start no services.
    struct Bus {
        daemon: Child,
        address: String,
    }

    impl Bus {
        /// `None` where `dbus-daemon` is not installed.
        fn start(name: &str) -> Option<Bus> {
            let config = std::env::temp_dir().join(format!("laqta-{}-{name}.conf", std::process::id()));
            std::fs::write(&config, CONFIG).expect("bus config");
            let mut daemon = Command::new("dbus-daemon")
                .arg(format!("--config-file={}", config.display()))
                .args(["--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .inspect_err(|e| {
                    // Not `eprintln`, which the test harness hides for a test that passes.
                    let _ = writeln!(std::io::stderr(), "portal test skipped: dbus-daemon: {e}");
                    let _ = std::fs::remove_file(&config);
                })
                .ok()?;
            let mut address = String::new();
            BufReader::new(daemon.stdout.take().expect("stdout")).read_line(&mut address).expect("address");
            let _ = std::fs::remove_file(&config);
            Some(Bus { daemon, address: address.trim().to_owned() })
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    #[derive(Default)]
    struct Desktop {
        /// Whether the portal finds the app's desktop entry.
        entry_found: AtomicBool,
        /// Whether the portal answers the next bind with an error and then goes away.
        dies_binding: AtomicBool,
        /// Whether the portal leaves `CreateSession` without an answer.
        hangs: AtomicBool,
        /// Whether the portal goes away for a moment at each bind.
        crashes_binding: AtomicBool,
        /// Whether the portal goes away for a moment at each registration.
        crashes_registering: AtomicBool,
        /// How many binds are answered with "something else happened".
        fails_binding: AtomicUsize,
        /// How long `CreateSession` takes, in ms.
        slow: AtomicU64,
        binds: AtomicUsize,
        registrations: AtomicUsize,
    }

    /// The portal's name leaves the bus for a moment, as when it is started again after a crash.
    async fn crash(c: &Connection) {
        // The test may be over and the connection closed.
        let _ = c.release_name("org.freedesktop.portal.Desktop").await;
        async_io::Timer::after(Duration::from_millis(50)).await;
        let _ = c.request_name("org.freedesktop.portal.Desktop").await;
    }

    /// A portal process: `stop` takes its name off the bus.
    struct Portal {
        connection: Connection,
        thread: thread::JoinHandle<()>,
    }

    impl Portal {
        fn start(bus: &Bus, desktop: &Arc<Desktop>) -> Portal {
            let connection = async_io::block_on(async {
                let c = zbus::connection::Builder::address(bus.address.as_str()).build().await.expect("connect");
                c.request_name("org.freedesktop.portal.Desktop").await.expect("name");
                c
            });
            let (served, desktop) = (connection.clone(), desktop.clone());
            let thread = thread::spawn(move || async_io::block_on(serve_portal(served, desktop)));
            Portal { connection, thread }
        }

        fn stop(self) {
            async_io::block_on(async {
                self.connection.release_name("org.freedesktop.portal.Desktop").await.expect("release");
                self.connection.close().await.expect("close");
            });
            self.thread.join().expect("portal thread");
        }
    }

    async fn serve_portal(c: Connection, desktop: Arc<Desktop>) {
        let mut registered = HashSet::new();
        // Connections whose id (none) was settled by a call other than `Register`.
        let mut anonymous = HashSet::new();
        let mut messages = MessageStream::from(&c);
        while let Some(Ok(m)) = messages.next().await {
            if m.message_type() != message::Type::MethodCall {
                continue;
            }
            let header = m.header();
            let sender = header.sender().expect("sender").to_string();
            let refuse = async |name: &str, text: &str| {
                let _ = c.reply_error(&header, name, &text).await;
            };
            match header.member().map(|member| member.as_str()).unwrap_or_default() {
                "GetAll" => {
                    let _ = c.reply(&header, &HashMap::from([("version", Variant::from(2u32))])).await;
                }
                "Get" => {
                    let _ = c.reply(&header, &Variant::from(2u32)).await;
                }
                "Register" if anonymous.contains(&sender) => {
                    refuse("org.freedesktop.portal.Error.Failed", "Connection already associated with an application ID").await;
                }
                "Register" if desktop.entry_found.load(Ordering::SeqCst) => {
                    registered.insert(sender);
                    desktop.registrations.fetch_add(1, Ordering::SeqCst);
                    let _ = c.reply(&header, &()).await;
                    if desktop.crashes_registering.load(Ordering::SeqCst) {
                        crash(&c).await;
                    }
                }
                "Register" => refuse("org.freedesktop.portal.Error.Failed", "App info not found").await,
                "CreateSession" if !registered.contains(&sender) => {
                    anonymous.insert(sender);
                    refuse("org.freedesktop.portal.Error.NotAllowed", "An app id is required").await;
                }
                "CreateSession" if desktop.hangs.load(Ordering::SeqCst) => {}
                "CreateSession" => {
                    let body = m.body();
                    let options: HashMap<String, OwnedVariant> = body.deserialize().expect("options");
                    async_io::Timer::after(Duration::from_millis(desktop.slow.load(Ordering::SeqCst))).await;
                    let session =
                        format!("/org/freedesktop/portal/desktop/session/{}/{}", peer(&sender), text(&options, "session_handle_token"));
                    answer(&c, &m, &sender, &options, HashMap::from([("session_handle", Variant::from(session))])).await;
                }
                "BindShortcuts" if desktop.dies_binding.swap(false, Ordering::SeqCst) => {
                    refuse("org.freedesktop.DBus.Error.NoReply", "the portal quit").await;
                    async_io::Timer::after(Duration::from_millis(50)).await;
                    c.release_name("org.freedesktop.portal.Desktop").await.expect("release");
                }
                "BindShortcuts" if desktop.crashes_binding.load(Ordering::SeqCst) => {
                    desktop.binds.fetch_add(1, Ordering::SeqCst);
                    refuse("org.freedesktop.DBus.Error.NoReply", "the portal quit").await;
                    crash(&c).await;
                }
                "BindShortcuts" => {
                    let body = m.body();
                    type Shortcuts = Vec<(String, HashMap<String, OwnedVariant>)>;
                    let (session, shortcuts, _, options): (ObjectPath<'_>, Shortcuts, String, HashMap<String, OwnedVariant>) =
                        body.deserialize().expect("bind");
                    let bound: Vec<(String, HashMap<String, Variant<'_>>)> = Vec::new();
                    if desktop.fails_binding.load(Ordering::SeqCst) > 0 {
                        desktop.fails_binding.fetch_sub(1, Ordering::SeqCst);
                        desktop.binds.fetch_add(1, Ordering::SeqCst);
                        answer_with(2, &c, &m, &sender, &options, HashMap::new()).await;
                        continue;
                    }
                    answer(&c, &m, &sender, &options, HashMap::from([("shortcuts", Variant::from(bound))])).await;
                    desktop.binds.fetch_add(1, Ordering::SeqCst);
                    // The user presses the first shortcut.
                    let fired = (session, shortcuts[0].0.as_str(), 0u64, HashMap::<String, Variant<'_>>::new());
                    let (path, interface) = ("/org/freedesktop/portal/desktop", "org.freedesktop.portal.GlobalShortcuts");
                    let _ = c.emit_signal(Some(sender.as_str()), path, interface, "Activated", &fired).await;
                }
                _ => {
                    let _ = c.reply(&header, &()).await;
                }
            }
        }
    }

    fn peer(sender: &str) -> String {
        sender.trim_start_matches(':').replace('.', "_")
    }

    fn text(options: &HashMap<String, OwnedVariant>, key: &str) -> String {
        String::try_from(options[key].clone()).expect("text option")
    }

    async fn answer(
        c: &Connection,
        m: &Message,
        sender: &str,
        options: &HashMap<String, OwnedVariant>,
        results: HashMap<&str, Variant<'_>>,
    ) {
        answer_with(0, c, m, sender, options, results).await;
    }

    /// Replies with the request's path, then sends its `Response`.
    async fn answer_with(
        code: u32,
        c: &Connection,
        m: &Message,
        sender: &str,
        options: &HashMap<String, OwnedVariant>,
        results: HashMap<&str, Variant<'_>>,
    ) {
        let path = format!("/org/freedesktop/portal/desktop/request/{}/{}", peer(sender), text(options, "handle_token"));
        let path = ObjectPath::try_from(path).expect("path");
        let _ = c.reply(&m.header(), &path).await;
        let _ = c.emit_signal(Some(sender), &path, "org.freedesktop.portal.Request", "Response", &(code, results)).await;
    }

    fn fires_within(fired: &mpsc::Receiver<KeyChord>) -> bool {
        fired.recv_timeout(Duration::from_secs(10)).is_ok()
    }

    fn bindings() -> [(KeyChord, Action); 1] {
        [("Ctrl+1".parse().expect("chord"), Action::PrintScreen)]
    }

    /// A portal that can't find the app's entry refuses the shortcuts; once it can, the next
    /// registration works without a restart of Laqta.
    #[test]
    fn a_refused_registration_works_once_the_portal_knows_the_app() {
        let Some(bus) = Bus::start("refused") else { return };
        let desktop = Arc::new(Desktop::default());
        let portal = Portal::start(&bus, &desktop);
        let shortcuts = PortalShortcuts { bus: Some(bus.address.clone()), ..Default::default() };
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });

        let refused = shortcuts.register(&bindings(), on_fire.clone());
        assert!(matches!(&refused[0].1, Err(PortError::Unsupported(why)) if why.contains("An app id is required")), "{refused:?}");

        desktop.entry_found.store(true, Ordering::SeqCst);
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        shortcuts.unregister_all();
        portal.stop();
    }

    /// The portal's sessions die with its process: the shortcuts are bound again in the next one.
    #[test]
    fn shortcuts_survive_a_portal_restart() {
        let Some(bus) = Bus::start("restart") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let shortcuts = PortalShortcuts { bus: Some(bus.address.clone()), ..Default::default() };
        let (tx, fired) = mpsc::channel();
        let registered = shortcuts.register(
            &bindings(),
            Arc::new(move |chord| {
                let _ = tx.send(chord);
            }),
        );
        assert!(registered[0].1.is_ok(), "{registered:?}");
        assert!(fires_within(&fired));

        portal.stop();
        let portal = Portal::start(&bus, &desktop);
        assert!(fires_within(&fired), "bound again after the restart");
        assert_eq!(desktop.binds.load(Ordering::SeqCst), 2);
        shortcuts.unregister_all();
        portal.stop();
    }

    /// A portal that dies while it binds fails the bind as well; that is a loss, not a refusal.
    #[test]
    fn a_portal_lost_while_binding_is_bound_again() {
        let Some(bus) = Bus::start("binding") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), dies_binding: true.into(), ..Default::default() });
        let first = Portal::start(&bus, &desktop);
        let shortcuts = PortalShortcuts { bus: Some(bus.address.clone()), ..Default::default() };
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        while desktop.dies_binding.load(Ordering::SeqCst) {
            thread::sleep(Duration::from_millis(10));
        }
        thread::sleep(Duration::from_millis(200));
        let second = Portal::start(&bus, &desktop);
        assert!(fires_within(&fired), "bound again");
        shortcuts.unregister_all();
        second.stop();
        drop(first);
    }

    /// A listener whose portal hangs ends once it is stopped, so later tries don't pile up.
    #[test]
    fn a_stopped_listener_does_not_wait_for_a_hung_portal() {
        let Some(bus) = Bus::start("hung") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), hangs: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let shortcuts = PortalShortcuts { bus: Some(bus.address.clone()), ..Default::default() };
        // Only the listener holds the callback, so it is freed when the listener ends.
        let on_fire: HotkeyCallback = Arc::new(|_| {});
        let listener = Arc::downgrade(&on_fire);
        let refused = shortcuts.register(&bindings(), on_fire);
        assert!(matches!(&refused[0].1, Err(PortError::Unsupported(why)) if why.contains("did not answer")), "{refused:?}");
        assert!(listener.upgrade().is_some(), "a slow portal may still answer");
        shortcuts.unregister_all();
        thread::sleep(Duration::from_secs(1));
        assert!(listener.upgrade().is_none(), "the listener ended");
        portal.stop();
    }

    /// The desktop's part of the portal: only its name and what it says it serves.
    fn start_backend(bus: &Bus) -> Connection {
        start_named_backend(bus, "fake", true)
    }

    fn start_named_backend(bus: &Bus, name: &str, answers: bool) -> Connection {
        const XML: &str = r#"<node><interface name="org.freedesktop.impl.portal.GlobalShortcuts"/></node>"#;
        async_io::block_on(async {
            let c = zbus::connection::Builder::address(bus.address.as_str()).build().await.expect("connect");
            c.request_name(format!("{BACKENDS}.{name}")).await.expect("name");
            let served = c.clone();
            thread::spawn(move || {
                async_io::block_on(async {
                    let mut messages = MessageStream::from(&served);
                    while let Some(Ok(m)) = messages.next().await {
                        if answers && m.message_type() == message::Type::MethodCall {
                            let _ = served.reply(&m.header(), &XML).await;
                        }
                    }
                });
            });
            c
        })
    }

    /// The backend holds the keys. When it restarts behind a portal that stays up, the portal says
    /// nothing, and the shortcuts are bound again.
    #[test]
    fn shortcuts_survive_a_backend_restart() {
        let Some(bus) = Bus::start("backend") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let backend = start_backend(&bus);
        let shortcuts = PortalShortcuts { bus: Some(bus.address.clone()), ..Default::default() };
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        async_io::block_on(backend.close()).expect("close");
        let backend = start_backend(&bus);
        assert!(fires_within(&fired), "bound again");
        // A backend that came back is not a reason to bind a third time.
        thread::sleep(Duration::from_secs(2));
        assert_eq!(desktop.binds.load(Ordering::SeqCst), 2);
        shortcuts.unregister_all();
        async_io::block_on(backend.close()).expect("close");
        portal.stop();
    }

    /// A backend too slow to answer does not hide the restart of another, nor its own.
    #[test]
    fn a_slow_backend_does_not_hide_a_restart() {
        let Some(bus) = Bus::start("slow-backend") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let slow = start_named_backend(&bus, "asleep", false);
        let backend = start_backend(&bus);
        let (shortcuts, _, _) = watched(&bus, 20);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        async_io::block_on(backend.close()).expect("close");
        let backend = start_backend(&bus);
        assert!(fires_within(&fired), "bound again");
        async_io::block_on(slow.close()).expect("close");
        assert!(fires_within(&fired), "bound again");
        shortcuts.unregister_all();
        async_io::block_on(backend.close()).expect("close");
        portal.stop();
    }

    /// Screenshots and recordings share one connection; a portal that restarts learns its id again.
    #[test]
    fn the_app_id_is_registered_again_with_a_portal_that_restarts() {
        let Some(bus) = Bus::start("app-id") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let connect = || async_io::block_on(zbus::connection::Builder::address(bus.address.as_str()).build()).expect("connect");
        let (watch, shared) = (connect(), connect());
        async_io::block_on(crate::app_id::register_on(shared.clone()));
        thread::spawn(move || {
            async_io::block_on(crate::app_id::keep_registered(&watch, None, Duration::from_millis(500), async || {
                crate::app_id::register_on(shared.clone()).await;
            }))
        });
        thread::sleep(Duration::from_millis(300));
        assert_eq!(desktop.registrations.load(Ordering::SeqCst), 1);
        portal.stop();
        let portal = Portal::start(&bus, &desktop);
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(desktop.registrations.load(Ordering::SeqCst), 2, "once for each portal");
        portal.stop();
    }

    /// A registrar that counts its rejections and the sessions that came up.
    fn watched(bus: &Bus, pace: u64) -> (PortalShortcuts, Arc<AtomicUsize>, Arc<AtomicUsize>) {
        let shortcuts = PortalShortcuts { bus: Some(bus.address.clone()), pace: Some(Duration::from_millis(pace)), ..Default::default() };
        let (rejected, restored) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let counter = rejected.clone();
        shortcuts.on_rejected(Arc::new(move |_| {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        let counter = restored.clone();
        shortcuts.on_restored(Arc::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
        }));
        (shortcuts, rejected, restored)
    }

    fn within(seconds: u64, done: impl Fn() -> bool) -> bool {
        let end = Instant::now() + Duration::from_secs(seconds);
        while Instant::now() < end {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(20));
        }
        false
    }

    /// "Something else happened" may be a backend that was not ready: one more try, and no more.
    #[test]
    fn a_failed_bind_is_tried_once_more() {
        let Some(bus) = Bus::start("other") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), fails_binding: 1.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let (shortcuts, rejected, _) = watched(&bus, 20);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire.clone())[0].1.is_ok());
        assert!(fires_within(&fired), "bound at the second try");
        assert_eq!(rejected.load(Ordering::SeqCst), 0);
        shortcuts.unregister_all();

        desktop.fails_binding.store(9, Ordering::SeqCst);
        desktop.binds.store(0, Ordering::SeqCst);
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(within(10, || rejected.load(Ordering::SeqCst) == 1));
        assert!(!shortcuts.serves(&bindings()));
        assert_eq!(desktop.binds.load(Ordering::SeqCst), 2);
        shortcuts.unregister_all();
        portal.stop();
    }

    /// A portal that comes back and hangs is a failed try, not the end of trying.
    #[test]
    fn a_portal_that_comes_back_hung_is_tried_again() {
        let Some(bus) = Bus::start("back-hung") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let (shortcuts, _, _) = watched(&bus, 20);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        desktop.hangs.store(true, Ordering::SeqCst);
        portal.stop();
        let portal = Portal::start(&bus, &desktop);
        thread::sleep(Duration::from_secs(2));
        desktop.hangs.store(false, Ordering::SeqCst);
        assert!(fired.recv_timeout(READY_WITHIN + Duration::from_secs(5)).is_ok(), "bound again");
        shortcuts.unregister_all();
        portal.stop();
    }

    /// Binding is what takes this portal down: it is left alone after a few tries.
    #[test]
    fn a_portal_that_keeps_going_down_is_left_alone() {
        let Some(bus) = Bus::start("loop") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), crashes_binding: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let (shortcuts, rejected, _) = watched(&bus, 5);
        assert!(shortcuts.register(&bindings(), Arc::new(|_| {}))[0].1.is_ok());
        assert!(within(20, || rejected.load(Ordering::SeqCst) > 0));
        let binds = desktop.binds.load(Ordering::SeqCst);
        assert!(binds <= 1 + QUICK_LOSSES as usize, "{binds} binds");
        thread::sleep(Duration::from_secs(1));
        assert_eq!(desktop.binds.load(Ordering::SeqCst), binds, "no more tries");
        assert!(!shortcuts.serves(&bindings()));
        shortcuts.unregister_all();
        portal.stop();
    }

    /// The portal stays away until every try has failed: the shortcuts are reported lost, and are
    /// bound and reported again when it is back.
    #[test]
    fn a_portal_that_comes_back_late_is_bound_again() {
        let Some(bus) = Bus::start("late-return") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let (shortcuts, rejected, restored) = watched(&bus, 5);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        portal.stop();
        assert!(within(20, || rejected.load(Ordering::SeqCst) == 1));
        assert!(!shortcuts.serves(&bindings()));
        let before = restored.load(Ordering::SeqCst);
        let portal = Portal::start(&bus, &desktop);
        assert!(fires_within(&fired), "bound again");
        assert_eq!(restored.load(Ordering::SeqCst), before + 1);
        assert!(shortcuts.serves(&bindings()));
        shortcuts.unregister_all();
        assert!(!shortcuts.serves(&bindings()));
        portal.stop();
    }

    /// The session comes up after `register` gave up on it: the app is told, so it isn't replaced.
    #[test]
    fn a_session_that_comes_up_late_is_reported() {
        let Some(bus) = Bus::start("late") else { return };
        let slow = u64::try_from(READY_WITHIN.as_millis()).expect("ms") + 1000;
        let desktop = Arc::new(Desktop { entry_found: true.into(), slow: slow.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let (shortcuts, _, restored) = watched(&bus, 20);
        assert!(shortcuts.register(&bindings(), Arc::new(|_| {}))[0].1.is_err());
        assert!(!shortcuts.serves(&bindings()));
        assert!(within(10, || restored.load(Ordering::SeqCst) == 1));
        assert!(shortcuts.serves(&bindings()));
        assert!(!shortcuts.serves(&[]), "other bindings are not served");
        shortcuts.unregister_all();
        portal.stop();
    }

    /// The portal had not seen the app's entry yet: screenshots get the app id once it has.
    #[test]
    fn a_failed_first_registration_is_made_later() {
        let Some(bus) = Bus::start("id-later") else { return };
        let desktop = Arc::new(Desktop::default());
        let portal = Portal::start(&bus, &desktop);
        let shared = async_io::block_on(zbus::connection::Builder::address(bus.address.as_str()).build()).expect("connect");
        assert!(!async_io::block_on(crate::app_id::register_on(shared.clone())));
        let tries = AtomicUsize::new(0);
        let register = async || {
            // Seen by the second try.
            desktop.entry_found.store(tries.fetch_add(1, Ordering::SeqCst) > 0, Ordering::SeqCst);
            crate::app_id::register_on(shared.clone()).await
        };
        async_io::block_on(crate::app_id::register_later(&[Duration::from_millis(10); 3], register));
        assert_eq!(desktop.registrations.load(Ordering::SeqCst), 1);
        assert_eq!(tries.load(Ordering::SeqCst), 2, "no more tries after it worked");
        portal.stop();
    }

    /// The portal is replaced after it got the id and before it is watched: the new one gets the id.
    #[test]
    fn a_portal_replaced_before_it_is_watched_gets_the_app_id() {
        let Some(bus) = Bus::start("id-race") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let connect = || async_io::block_on(zbus::connection::Builder::address(bus.address.as_str()).build()).expect("connect");
        let (watch, shared) = (connect(), connect());
        let known = portal.connection.unique_name().cloned();
        async_io::block_on(crate::app_id::register_on(shared.clone()));
        portal.stop();
        let portal = Portal::start(&bus, &desktop);
        thread::spawn(move || {
            async_io::block_on(crate::app_id::keep_registered(&watch, known, Duration::from_millis(5), async || {
                crate::app_id::register_on(shared.clone()).await;
            }))
        });
        assert!(within(5, || desktop.registrations.load(Ordering::SeqCst) == 2), "registered with the new one");
        thread::sleep(Duration::from_millis(300));
        assert_eq!(desktop.registrations.load(Ordering::SeqCst), 2, "once");
        portal.stop();
    }

    /// Registering is what takes this portal down: it is left alone after a few tries.
    #[test]
    fn a_portal_that_registering_takes_down_is_left_alone() {
        let Some(bus) = Bus::start("id-loop") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), crashes_registering: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let connect = || async_io::block_on(zbus::connection::Builder::address(bus.address.as_str()).build()).expect("connect");
        let (watch, shared) = (connect(), connect());
        let kept = thread::spawn(move || {
            async_io::block_on(crate::app_id::keep_registered(&watch, None, Duration::from_millis(5), async || {
                crate::app_id::register_on(shared.clone()).await;
            }))
        });
        thread::sleep(Duration::from_millis(100));
        // The first loss; each registration after it brings the next.
        async_io::block_on(crash(&portal.connection));
        assert!(within(20, || kept.is_finished()), "given up");
        let registrations = desktop.registrations.load(Ordering::SeqCst);
        assert!((2..=8).contains(&registrations), "{registrations} registrations");
        thread::sleep(Duration::from_millis(200));
        portal.stop();
    }

    /// The one more try is for each loss: a portal that restarts later gets it again.
    #[test]
    fn a_failed_bind_is_tried_once_more_after_each_restart() {
        let Some(bus) = Bus::start("other-again") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), fails_binding: 1.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let (shortcuts, rejected, _) = watched(&bus, 20);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        desktop.fails_binding.store(1, Ordering::SeqCst);
        portal.stop();
        let portal = Portal::start(&bus, &desktop);
        assert!(fires_within(&fired), "bound again");
        assert_eq!(rejected.load(Ordering::SeqCst), 0);
        shortcuts.unregister_all();
        portal.stop();
    }

    /// Only the backend was away, behind a portal that stayed up: its return is noticed as well.
    #[test]
    fn a_backend_that_comes_back_late_is_bound_again() {
        let Some(bus) = Bus::start("late-backend") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let backend = start_backend(&bus);
        let (shortcuts, rejected, _) = watched(&bus, 5);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_ok());
        assert!(fires_within(&fired));
        // Stands for a session that can't be made without the backend.
        desktop.entry_found.store(false, Ordering::SeqCst);
        async_io::block_on(backend.close()).expect("close");
        assert!(within(20, || rejected.load(Ordering::SeqCst) == 1));
        desktop.entry_found.store(true, Ordering::SeqCst);
        let backend = start_backend(&bus);
        assert!(fires_within(&fired), "bound again");
        shortcuts.unregister_all();
        async_io::block_on(backend.close()).expect("close");
        portal.stop();
    }

    /// A save while the portal is away registers again and is refused; the return is still noticed.
    #[test]
    fn a_registration_refused_while_the_portal_is_away_is_made_when_it_is_back() {
        let Some(bus) = Bus::start("save") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let (shortcuts, _, restored) = watched(&bus, 5);
        let (tx, fired) = mpsc::channel();
        let on_fire: HotkeyCallback = Arc::new(move |chord| {
            let _ = tx.send(chord);
        });
        assert!(shortcuts.register(&bindings(), on_fire.clone())[0].1.is_err());
        shortcuts.unregister_all();
        assert!(shortcuts.register(&bindings(), on_fire)[0].1.is_err());
        assert!(!shortcuts.serves(&bindings()));
        let portal = Portal::start(&bus, &desktop);
        assert!(fires_within(&fired), "bound when it is back");
        assert!(shortcuts.serves(&bindings()));
        assert_eq!(restored.load(Ordering::SeqCst), 1, "only the last registration");
        shortcuts.unregister_all();
        portal.stop();
    }

    /// A portal whose process is not known may have been replaced since the session was made.
    #[test]
    fn a_portal_of_unknown_owner_counts_as_lost() {
        let Some(bus) = Bus::start("owner") else { return };
        let desktop = Arc::new(Desktop { entry_found: true.into(), ..Default::default() });
        let portal = Portal::start(&bus, &desktop);
        let desk = Desk { bus: Some(bus.address.clone()), pace: PACE };
        let mut live = async_io::block_on(open(&desk)).expect("open");
        assert!(live.owner.is_some());
        live.owner = None;
        portal.stop();
        let portal = Portal::start(&bus, &desktop);
        let lost = async {
            portal_lost(&live).await;
            true
        };
        let waited = async {
            async_io::Timer::after(Duration::from_secs(2)).await;
            false
        };
        assert!(async_io::block_on(future::or(lost, waited)), "the replacement went unnoticed");
        portal.stop();
    }

    #[test]
    fn the_backend_the_desktop_prefers_comes_first() {
        let kde = "[preferred]\ndefault=kde\norg.freedesktop.impl.portal.Settings=kde;gtk;\n";
        assert_eq!(preferred_in(kde), ["kde"]);
        let own = "[preferred]\ndefault = gtk;\norg.freedesktop.impl.portal.GlobalShortcuts = hyprland; gtk;*\n";
        assert_eq!(preferred_in(own), ["hyprland", "gtk"]);
        assert!(preferred_in("[preferred]\ndefault=*\n").is_empty());
        let running = ["gnome", "gtk", "hyprland"].map(|name| (name.to_owned(), format!("{BACKENDS}.{name}"))).to_vec();
        let order = in_order(running, &preferred_in(own));
        let expected = [(true, "hyprland"), (true, "gtk"), (false, "gnome")];
        assert_eq!(order, expected.map(|(preferred, name)| (preferred, format!("{BACKENDS}.{name}"))));
    }
}
