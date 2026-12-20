# Multi-monitor fixes

*   **Author:** Etherll
*   **Status:** Draft
*   **Date:** 2026-12-19

--------------------------------------------------------------------------------

## Overview

Laqta captures, records and places windows on the wrong monitor, or at the wrong scale, on many setups with two or more monitors. A test pass and source review on 2026-12-18 and 2026-12-19 listed 32 bugs: 18 were reproduced, and 14 were traced in the source but not run. This design fixes them by cause, inside the module boundaries that [`ARCHITECTURE.md`](../docs/ARCHITECTURE.md) already sets. Project terms are in the [glossary](../docs/GLOSSARY.md). GPUI is the UI toolkit Laqta uses.

## The Problem

On sway, each monitor can show the other monitor's picture in the region overlay. This happened in 13 of 28 launches of the installed 0.6.0, and it also happens on the current branch. The user then selects and saves content from a screen they were not looking at. On Wayland with monitors of different scales, the overlay covers only part of one screen, and a recording contains a different area from the one selected.

The 32 bugs have six causes. Each bug is described in the [bug checklist](#bug-checklist).

| Cause | What goes wrong | Bugs |
| - | - | - |
| **A. Displays are guessed from geometry** | Code decides which display is which from its position and size. GPUI reports every display at 0,0 on sway and macOS, and on Windows two displays with different scales can have overlapping logical positions. | B1, B4, B19, B21, B26, B27, B32 |
| **B. A scale is used that is not the monitor's** | A rectangle is converted with another monitor's or window's scale, or is rounded from logical units. The main case is Wayland: frames use one scale for the whole desktop (the largest), but the overlay and the recorder convert with a single window's or stream's own scale. | B6, B10 to B15, B24, B28 |
| **C. Nothing says which monitor the user is on** | With no focused window or pointer position, code falls back to the first output in a list, or to the centre of the desktop. | B2, B3, B9 |
| **D. X11 looks like one large display** | GPUI reports one display for the whole X11 desktop, so windows land in areas no monitor shows. | B17, B18, B31 |
| **E. An adapter breaks its contract** | `ARCHITECTURE.md` §4.4 says a stream that cannot record across monitors answers `Unsupported`. The Wayland stream answers `Failed`, so the clip to the larger part never runs. | B5 |
| **F. Separate local faults** | Each has its own cause. | B7, B8, B16, B20, B22, B23, B25, B29, B30 |

### How it works today

1.  `ScreenSource` captures one frame per monitor. On Wayland, frames of lower-scale monitors are enlarged to the largest scale.
2.  The Region session shows each frame in its own overlay window. Frames and GPUI displays are paired by position, which is where cause A comes in.
3.  The frames are joined into one desktop picture. A selection is a rectangle in that picture, and the saved image is a crop of it. "Capture entire screen" saves the whole picture.
4.  The Recording session gives the same kind of rectangle to a `ScreenStream`. The recording bar, countdown and corner marks are placed from it.

Two coordinate spaces meet in these steps:

| Platform | Desktop pixels (frames, selections, areas) | Logical positions (windows, pointer) |
| - | - | - |
| Wayland | Built by Laqta from the logical layout. Decision 1 changes how | One continuous space, set by the compositor |
| macOS | Built by Laqta from the logical layout (ADR 030) | One continuous space, in points |
| Windows | One continuous space, set by the system | Each monitor's origin over its own scale, so monitors can overlap |
| X11 | One continuous space, set by RandR | The same space over one scale |

## Goals

1.  **Right screen.** Each overlay window shows its own monitor's picture on every launch: 0 swaps in 30 launches each on the `same`, `mixed` and `three` layouts of the [test script](#test-layouts).
2.  **Right pixels.** On every test layout, a selection or recording contains the area the user marked. The one exception is the outline of a window that crosses monitors of different scales (Decision 1).
3.  **Right place.** On every test layout, the countdown, recording bar and corner marks open on the monitor that holds the area, and the capture toolbar opens on the one that holds the selection. Toasts on Wayland open on the monitor in use. Every window opens fully on a monitor that exists.
4.  **Nothing ticked on trust.** A bug is *fixed* when its check fails before the change and passes after it. It is *verified*, and ticked, only after a run on the platform it affects. A bug marked *code only* is fixed from the source now, and stays unticked with the note "fixed, not verified" until someone runs it there.
5.  **No regression.** Single-monitor behaviour stays the same, except for B6, B7 and B15, which also affect one monitor, and B31 on a HiDPI X11 monitor. "Capture entire screen" looks as it does today unless the user changes the new setting. Hotkey to overlay must stay under 120 ms (§1.2), and a region capture must not use more memory than before.

## Non-Goals

*   Recording one video across several monitors. On Windows and Wayland the larger part is recorded (§4.4). On macOS the part on the display under the area's centre is recorded (ADR 030). This work changes neither rule.
*   Replacing or forking GPUI. It stays pinned ([ADR 002](../docs/adr/002-gpui-pinned.md)).
*   A setting to choose a monitor by hand for toasts or captures.
*   Remembering window positions per monitor.
*   HDR work beyond B23.
*   Bringing a region capture on two 4K monitors under the 150 MB budget of §1.2. By buffer size it already needs about 199 MB at equal scales. That is a separate issue.

## Architecture rules this work must follow

Section numbers refer to `docs/ARCHITECTURE.md`.

| Rule | Source | What it means here |
| - | - | - |
| Dependencies point inward | §2, §3 | No new edge between crates. `laqta-platform-*` still depends only on `laqta-ports` and `laqta-domain` |
| Port types use Laqta's words | §2.3, ADR 024 | No `wl_output`, `HMONITOR` or GPUI display type in a port. `MonitorId` is the shared name for a monitor |
| DPI facts come from platform code | §2.1 (`geometry`) | The adapter supplies each monitor's rectangles and scale, and a presenter applies them to place windows. The domain and the application work in physical pixels only |
| Seam rule | §2.3, ADR 021 | A new port needs two production adapters, or one plus a fake that a deep module's tests need |
| `Unsupported`, not capability flags | ADR 018 | A platform that cannot answer says so, and the caller handles that one error |
| Adapters do not choose | §4.4, ADR 018 | Clipping an area to a monitor stays in the Recording session |
| `ScreenSource` returns one frame per monitor | §2.3 | The set of frames stays the source of truth for a capture |
| Placement rules live in presenters, without GPUI | ADR 017 | They go in `presenters/` and are unit tested. `cargo xtask check-deps` enforces the import rule |
| Views compute no business results | §5 | Views convert GPUI values, call a presenter, and paint |
| Tests sit at each module's interface | §6 | Region and Recording session tests use fakes; each platform port has a contract test |

## Open Questions

*   **Q1. Who can verify the bugs this machine cannot run?** Needed: Windows with two monitors, mixed DPI and one rotated (B19 to B25, B29); a Mac with two displays (B26 to B29); GNOME with two monitors (B32); Plasma with mixed scales (the KWin paths). Owner: Etherll. Until someone is found, these fixes are released and stay unticked (see [Risks](#risks)).

Settled on 2026-12-19: B6, B7, B15 and B29 stay in scope, and bugs nobody has reproduced are fixed now and not held back.

## Critical User Journeys (CUJs)

### CUJ 1: Select a region with two monitors

*   **Given**: two monitors with the same scale, on sway, and Laqta just started.
*   **When**: the user presses the region hotkey and drags over something on the right monitor.
*   **Then**: each monitor shows its own frozen picture, and the saved image holds what was under the drag.

### CUJ 2: Select and record with mixed scales

*   **Given**: a monitor at scale 1 next to one at scale 1.5.
*   **When**: the user selects an area on the scale 1 monitor, for a screenshot and then for a recording.
*   **Then**: the overlay covers that whole monitor, and both files show the selected area.

### CUJ 3: Record an area that crosses two monitors

*   **Given**: Windows or Wayland, and an area with its larger part on the right monitor.
*   **When**: the user starts the recording and, on Wayland, shares the right monitor when asked.
*   **Then**: the larger part is recorded, and a message says the area was clipped.

### CUJ 4: Capture the monitor in use

*   **Given**: sway or KWin, with focus on a monitor that has no windows.
*   **When**: the user runs "Capture active monitor".
*   **Then**: that monitor is captured, and the toast appears on it.

### CUJ 5: Capture a saved area after the monitors change

*   **Given**: a custom area saved for the left monitor.
*   **When**: the user connects a monitor with a higher scale and runs "Capture custom region".
*   **Then**: the same area of the left monitor is captured. If the left monitor is disconnected, nothing is captured, and a message names it and the setting to change.

### CUJ 6: Capture the entire screen with mixed scales

*   **Given**: a 1920x1080 monitor at scale 1 left of a 3840x2160 one at scale 2, on Wayland.
*   **When**: the user runs "Capture entire screen".
*   **Then**: the image looks as it does in 0.6.0, with both monitors at matching sizes and no empty space. With another choice in Settings, the left monitor keeps its real size.

## Technical Plan (Architecture)

### Decision 1: each monitor keeps its own pixels

*Decided by the author on 2026-12-19.*

The Wayland adapters adopt the rule ADR 030 already sets for macOS, with one rounding correction. In order:

1.  **Size**: a monitor's pixel size is its mode, with width and height swapped when it is turned by 90 or 270 degrees. It is never worked out from logical units. This fixes B15.
2.  **Scale**: pixel width over logical width, taken to the nearest step of 1/120 when both logical sides agree with that step. Compositors round or cut logical sizes to whole numbers, so the plain ratio is a little off. Every Wayland adapter takes it from the same function.
3.  **Origin**: the logical origin times the largest scale among the monitors, rounded.
4.  **Correction**: monitors are placed left to right for x, and top to bottom for y. An origin takes the far edge of a monitor it touches in the logical layout, if that monitor's pixels fill its logical size at the largest scale to within one logical pixel. This removes rounding errors only. It never closes a real gap.

No frame is enlarged and no two monitor rectangles overlap, so a pixel names one monitor. Expected results, which are also the unit tests:

| Layout (pixels at scale, logical origin) | Pixel origins |
| - | - |
| 2560x1440 at 1.25; 2560x1440 at 1.25 at 2048,0 | 0,0 and 2560,0 |
| 2560x1440 at 1.5; 2560x1440 at 1.5 at 1707,0 | 0,0 and 2560,0 |
| 1920x1080 at 1; 3840x2160 at 2 at 1920,0 | 0,0 and 3840,0 |
| 1920x1080 at 1; 1920x1080 at 1 at 1920,0; 3840x2160 at 2 at 3840,0 | 0,0 and 3840,0 and 7680,0 |
| 1920x1080 at 1; 3840x2160 at 2 at 0,1080 | 0,0 and 0,2160 |
| 3840x2160 at 2; 1920x1080 at 1 at -1920,0 | 0,0 and -3840,0 |

What follows from this:

*   **Conversion is per monitor.** This fixes B10, B11 and B12 on Wayland and B28 on macOS. The rule for each platform is under [Converting between pixels and window positions](#converting-between-pixels-and-window-positions).
*   **Captures of one monitor are native on wlroots** (B13). KWin and the portal deliver one joined picture, so their lower-scale parts are reduced to the monitor's own size. That gives the right size, but resampled pixels.
*   **The pixel space has gaps when scales differ.** In the third layout above, the left monitor ends at x = 1920 and its neighbour starts at 3840. When all monitors share one scale, there are no gaps. Two monitors at 1.25, as on the author's desktop, keep the coordinates they have today.
*   **A region drawn across such monitors includes the gap**, which is transparent in the saved image. "Capture entire screen" does not have to: see Decision 4.
*   **A window across two such monitors has no exact rectangle.** It takes the scale of the monitor under its centre, as on macOS, so part of its outline is off.
*   **B14 is only partly fixed.** A saved area on a monitor at the origin stays put. One on another monitor still moves when the largest scale changes, so the area also needs its monitor stored (Decision 3).

### Decision 2: a `Monitors` port

*Decided by the author on 2026-12-19.*

One new port in `laqta-ports` lists the monitors (ID, name, pixel rectangle, scale, primary) and names the one in use. It meets the seam rule: every platform has an adapter, and the dispatcher and Recording session tests need its fake.

What follows from this:

*   **"In use" has one meaning per platform.** On sway and KWin it is the focused output. On Windows, X11 and macOS it is the monitor under the pointer. Other desktops answer `Unsupported`.
*   **There is one fallback order.** When `in_use` fails, is unsupported or is late, the caller takes the primary monitor, then the first by position (smallest x, then smallest y). Wayland names no primary, so its adapters mark the output at the logical origin, or none. The result no longer depends on list order.
*   **When `list` fails**, a window opens where GPUI puts it, a recording goes on without the check for B5, and a saved area that names a monitor stops with a message.
*   **It fixes B2 and B9**, and gives the countdown (B4), the stored area (B14) and the unplugged-monitor check (B30) the same list. B3 does not need it: see the fix table.
*   **The list and the frames can disagree** when a monitor is connected between the two calls. For a capture, the frames win (§2.3). A monitor named by the port but missing from the frames is skipped, and the fallback order goes on.
*   **It adds no capability flag** and no GPUI or OS type to the port.

### Decision 3: a saved area names its monitor (B14)

*Decided by the author on 2026-12-19.*

The custom area gains an optional monitor. With one, the rectangle is measured from that monitor's top-left corner, in that monitor's own pixels. Without one, it is in desktop pixels.

```json
{ "custom_region": { "x": 200, "y": 200, "width": 800, "height": 600 }, "custom_region_monitor": "DP-2" }
```

What follows from this:

*   **The settings version stays at 2.** `CaptureOptions` already fills in missing fields, so old files load with no migration. 0.6.0 ignores the new field, and would read the rectangle as desktop pixels.
*   **Only the ID is stored.** The name adds nothing on Windows and macOS, where it is the ID or is made from it. If the system gives a monitor a new ID, which macOS can do on reconnect, the area counts as missing its monitor.
*   **A missing monitor stops the action.** Laqta does not pick another one. The message is: "The monitor for the custom area (DP-2) isn't connected. Choose another under Capture in Settings."
*   **An area is cut to its monitor** when it no longer fits, for example after a resolution change. If nothing is left, the message is: "The custom area is outside its monitor. Change it under Capture in Settings."
*   **Old areas can move once.** Phase 2 changes desktop pixels on Wayland with mixed scales, so an area saved by 0.6.0 can then name another place. Phases 2 and 3 are released together, and the release notes ask those users to set the area again.
*   **The last region and the last recording area are not settings.** Both are kept in memory until Laqta exits, in desktop pixels. Rectangles that are on no monitor are dropped, and when none is left the user draws a new one (B30). They can still move if the scales change while Laqta runs.

### Decision 4: a setting for full-screen captures with mixed scales

*Decided by the author on 2026-12-19.*

"Capture entire screen" gets a choice of three layouts. The default is today's look. For a 1920x1080 monitor at scale 1 left of a 3840x2160 one at scale 2:

| Choice in Settings | What it does | Image | Empty |
| - | - | - | - |
| **Match sizes** (default) | Enlarges lower-scale monitors to the largest scale, as 0.6.0 does on Wayland | 7680x2160 | 0% |
| **Real size, keep positions** | Places each monitor at its desktop pixel position | 7680x2160 | 37.5% |
| **Real size, side by side** | As above, then removes every row and column that no monitor covers | 5760x2160 | 16.7% |

What follows from this:

*   **Only the joined picture changes.** Frames, selections, recordings and captures of one monitor keep their own pixels.
*   **The adapter says how much room a monitor has.** `MonitorLayout` carries `room`: the monitor's rectangle at the largest scale. Decision 1 leaves exactly that much space, so "Match sizes" needs no layout of its own. On Windows and X11 `room` equals the pixel rectangle, so all three choices give the same image and the setting is not shown.
*   **macOS changes.** Full-screen captures there have the gap today (ADR 030), and "Match sizes" fills it.
*   **The overlay's full-screen command uses the setting too.** A region drawn by hand does not.
*   **If the monitor list cannot be read**, the picture is joined as "Real size, keep positions".

### How the pieces fit

Arrows show the flow of data.

```mermaid
flowchart TB
    subgraph platform["Platform adapters"]
        WL["Wayland: outputs, sway, KWin"]
        X11["X11: RandR"]
        WIN["Windows"]
        MAC["macOS"]
    end
    subgraph ports["laqta-ports"]
        M["Monitors: list, in_use"]
        S["ScreenSource: one frame per monitor"]
    end
    subgraph app["laqta-app"]
        D["Dispatcher"]
        RS["Region session"]
        RC["Recording session"]
    end
    subgraph ui["laqta-ui"]
        PR["presenters/monitor_placement (no GPUI)"]
        PL["placement.rs (GPUI displays)"]
        V["Overlay, toasts, pins, recording bar"]
    end
    MAIN["apps/laqta: MonitorId to GPUI display"]
    WL & X11 & WIN & MAC --> M
    WL & X11 & WIN & MAC --> S
    M --> D & RS & RC
    S --> D & RC
    M --> PL
    MAIN --> PL
    SET["Settings: saved area, full-screen layout"] --> D & RC
    PL --> PR
    PR --> V
```

### The `Monitors` port

```text
Monitors
  list()    -> Result<[MonitorLayout], PortError>       synchronous; on Wayland, one compositor round trip
  in_use()  -> future of Result<MonitorId, PortError>   Unsupported where the desktop cannot say

MonitorLayout
  monitor   Monitor      the same ID, pixel rect and scale a frame carries
  logical   x, y, w, h   where the desktop places this monitor's windows
  room      PhysRect     the pixel rect at the largest scale; equals the pixel rect on Windows and X11
```

*   **Who calls `list`.** The application runs it through `Spawner::run_blocking`. The UI calls it directly when it opens a window, as it already does for `wayland_outputs`. Nothing is cached.
*   **`logical` comes from the adapter** (§2.1). The UI stops working it out from GPUI's displays, which are wrong on sway and macOS. On X11 it is the pixel rectangle over GPUI's one scale.
*   **`list` and the frames use the same IDs and rectangles.** Each adapter builds both from one function, and a contract test compares them.
*   **It replaces two hooks.** `UiServices::wayland_outputs` and `UiServices::logical_rect` are removed, so there is one source for monitor positions.

### Matching a monitor to a GPUI display

`apps/laqta` supplies a function from `MonitorId` to the key GPUI gives the same display. It is the only place that may know both sides. It already does this for the recording bar on Wayland.

```text
enum DisplayKey { Uuid(u128), Id(u64) }
UiServices::display_key   Fn(&MonitorId) -> Option<DisplayKey>
Screen                    gains uuid: Option<u128>, beside the id it has
pair(frames: &[(PhysRect, Option<DisplayKey>)], screens: &[Screen]) -> Vec<Slot>
```

| Platform | Key | Test value |
| - | - | - |
| Wayland | UUID v5 (DNS namespace) of the output name in UTF-8. The name is the `MonitorId` | `HEADLESS-1` gives `2a7561af-ca51-5fd2-87f5-b2adb357cf87` |
| Windows | UUID v5 (DNS namespace) of the device name as GPUI reads it: UTF-16, padded with zeros to 32 units, each unit big-endian. `MonitorId` is the same name cut at the first zero | `\\.\DISPLAY1` gives `78692035-3a04-52f3-a2bf-1133155ae828` |
| macOS | The Core Graphics ID: the `MonitorId` read as a number | `"69733248"` gives 69733248 |
| X11 | None. GPUI has one display, and windows are placed by desktop position | |

`pair` follows two rules:

*   **If any frame matches by key**, those matches are kept, and a frame with no match gets no display, as today for a display GPUI does not know.
*   **If no frame matches**, the present matching by position is used. X11 needs it, and so does the portal's single joined frame. When keys were given, this is logged as a warning with both lists, because it can mean that a GPUI upgrade changed its IDs.

### Converting between pixels and window positions

One set of functions in `presenters/monitor_placement` replaces the conversions now spread over `overlay.rs`, `recording_bar.rs` and `pin_window.rs`:

*   **Pointer to pixel, Windows and X11**: the window's pixel origin plus the position in the window times the window's scale. This is the present formula. It holds for a drag that leaves the window, because desktop pixels are continuous there.
*   **Pointer to pixel, Wayland and macOS**: the window's logical origin plus the position in the window gives a point in the logical space. Find the monitor that holds it, or the nearest one, and use that monitor's pixel origin and scale. Logical positions must not be used this way on Windows, where they can overlap.
*   **Pixel rectangle to window position**: `window_rect(rect, layouts)` uses the monitor that holds the rectangle's centre, else the one it covers most. It returns that monitor's ID and the rectangle in its logical space. A recording area is first cut to the monitor it returns, because macOS records only that part.
*   **Handle and grab sizes** follow the scale of the monitor that holds the selection's centre, else the one it covers most, else the one under the pointer. Today they use the largest scale, which would draw them twice as large on a scale 1 monitor beside a scale 2 one.

### Windows that belong to no area

`placement::main_display` gives way to one function, used by `chrome::centered`, the tray menu, the actions toolbar, toasts and pins:

```text
home(cx) -> Option<Home>
Home { display, work: Bounds<Pixels>, has_work_area: bool }
```

On X11, `work` is the rectangle of the primary monitor from the port, else of the first by position. Everywhere else it is the primary display's `visible_bounds()`, as today, so windows stay clear of the taskbar.

### How each bug is fixed

| Phase | Bug | Fix | Where |
| - | - | - | - |
| 1 | B1, B21, B26 | Pair overlay windows with displays by key | `monitor_placement`, `placement.rs` |
| 1 | B2 | The focused window's monitor, else `in_use`, else the fallback order. Both are asked at once, with 500 ms for the whole lookup | `dispatcher.rs` |
| 1 | B3 | Open Wayland toasts without naming a display. GPUI then names no output, and the compositor chooses. Toasts elsewhere do not move | `toast.rs` |
| 1 | B4, B19, B27 | Place the countdown, bar and marks with `window_rect`. Positions are given relative to the display on macOS and Wayland, where windows are placed that way | `recording_bar.rs` |
| 1 | B5 | The adapter cuts the area to the desktop and compares it with the list before it opens the portal. It answers `Unsupported` when no single monitor holds it. The session's existing clip then runs, so the user is asked to share once. Choosing the wrong screen in the picker is still a `Failed` with its message | `stream/mod.rs` |
| 1 | B9 | Start the region session's pointer on the `in_use` monitor, until the pointer moves. It is asked for when the capture starts, after any capture delay | Region session, `domain::region` |
| 2 | B6, B24 | Size a pin with the scale of the monitor it opens on. On Wayland that is known only once the window is open, so size and zoom are set then. The compositor decides which monitor that is | `pin_window.rs` |
| 2 | B10, B11, B28 | Convert per monitor, as above | `overlay.rs`, `monitor_placement` |
| 2 | B12 | Cut the recording area in the pixels of the monitor the stream shows | `stream/pipewire_frames.rs` |
| 2 | B13, B15 | Take each frame at its own size. Reduce the lower-scale parts of a KWin or portal picture | `wayland/layout.rs`, `capture_wayshot.rs`, `capture_portal.rs` |
| 3 | B14 | Decision 3 | `laqta-domain`, dispatcher, Recording session, Settings |
| 3 | B30 | A remembered area that is on no monitor counts as none, so the user draws a new one | Recording session, dispatcher |
| 4 | B17, B18 | Use the port's monitor rectangles, not GPUI's single X11 display | `placement.rs`, `recording_bar.rs` |
| 4 | B31 | Report the scale GPUI uses (`Xft.dpi`) in place of a fixed 1.0. Reproduce it first | `x11/capture.rs` |
| 5 | B7 | Cut a clicked window to the desktop. Do not move it inside | `domain::region` |
| 5 | B8, B16 | Only the monitor that owns the toolbar draws the size label, placed on the part of the selection it shows | `overlay.rs`, `capture_toolbar` |
| 5 | B20 | The Windows screen reference carries the area in unrotated pixels and the turn to apply. Only `ddagrab` reads them | `laqta-ports`, `stream.rs`, `argv.rs` |
| 5 | B22 | Losing activation drops only a press that began in that window | `overlay.rs` |
| 5 | B23 | Take only the rotated monitor with Windows.Graphics.Capture. The others stay on DXGI | `capture_dxgi.rs` |
| 5 | B25 | Keep the pop-up correction per monitor scale | `popup.rs` |
| 5 | B29 | On Windows and macOS, open one test window per monitor. A click changes the colour on all, and closing one closes all. Linux keeps one window | `tools_window.rs` |
| 5 | B32 | Where the compositor has no layer-shell (GNOME), each overlay is an ordinary fullscreen window that cannot name its output. Each one shows the frame of the display it landed on, which GPUI reports once it is mapped. If two land on one monitor, the other stays uncovered | `overlay.rs` |

B32 is ticked when every window that opens shows the right picture. Covering every monitor needs a change in GPUI (see [Future Improvements](#future-improvements)).

### Order of work

Each phase is one pull request.

| Phase | Content | Fixes |
| - | - | - |
| 1 | `Monitors` port, matching by key, monitor in use, and the §4.4 fix | B1 to B5, B9, B19, B21, B26, B27 |
| 2 | Own pixels per monitor on Wayland, one set of conversions, and the full-screen setting | B6, B10 to B13, B15, B24, B28 |
| 3 | Saved areas name their monitor | B14, B30 |
| 4 | X11 placement and scale | B17, B18, B31 |
| 5 | Separate local faults, and the GNOME fallback | B7, B8, B16, B20, B22, B23, B25, B29, B32 |

Phase 1 comes first because the others read the port. It keeps today's single Wayland scale, so the port and the frames change together in phase 2. Phases 2 and 3 go into one release (Decision 3). Phase 5 comes after phase 2, because both edit `overlay.rs` and `domain/src/region.rs`. Phases 1, 4 and 5 can each be released alone.

### Records and documents

*   A new **ADR 036** covers the `Monitors` port, the per-monitor pixel space on Wayland and the full-screen setting. It applies ADR 030's layout rule to Wayland and adds the rounding correction, which macOS does not have.
*   `docs/ARCHITECTURE.md` gets the port's row in §2.3, the Wayland stream in §4.4 and the ADR in §9. `docs/GLOSSARY.md` gets "Monitors" and "Monitor in use".
*   `deps-policy.toml` does not change, because no crate gains a dependency on another.

### Risks

| Risk | Effect | Answer |
| - | - | - |
| Fixes for B19 to B29 and B32 are released without a run on their platform | A wrong fix reaches Windows, macOS or GNOME users | Accepted by the author. Unit tests cover the rules that are pure. In phase 5 each fix is its own commit, so one can be reverted alone. The phase 1 and 2 fixes (B19, B21, B24, B26 to B28) share code with the Wayland fixes and cannot. The release notes name these fixes and ask for reports |
| Matching relies on how GPUI builds its IDs | A GPUI upgrade could bring back swapped monitors | Fixed test values in `apps/laqta`, a warning in the log, and the sway runs |
| Phase 2 changes every Wayland converter at once | One that is missed is off, but only on mixed scales | The mixed-scale layouts must pass before phase 2 is merged |
| The port and GPUI can disagree for a moment after a monitor is plugged in | A monitor GPUI does not know yet gets no overlay, as today | Accepted. The capture still contains it |
| A compositor may put a toast with no named output on another monitor than the focused one | B3 stays open there | The sway run checks it before the change is merged. If it fails, use `in_use` for toasts instead |
| Some saved areas move once on mixed scales | "Capture custom region" takes the wrong place until it is set again | Release notes (Decision 3) |
| KWin and portal captures of lower-scale monitors are resampled | Small text and colours can differ slightly from the screen | Phase 2 first tries one KWin capture per output |

## Alternatives Considered

The author chose between these options on 2026-12-19. "Reason for rejection" states the cost that the chosen option avoids.

### Scale model (Decision 1)

#### One desktop scale for all monitors

Keep enlarging lower-scale monitors to the largest scale, and fix the code that converts with the wrong number.

*   **Pros**: the fewest files change. The pixel space has no gaps, so a full-screen capture has no transparent strip.
*   **Cons**: frames of lower-scale monitors stay enlarged in memory. An image that crosses monitors keeps its enlarged part.
*   **Reason for rejection**: Captures are not native without a second resize, and Wayland would keep a different rule from macOS.

#### The compositor's logical units

Store selections and areas in logical units, and draw each crop at the highest scale it touches.

*   **Pros**: a saved area stays in place when a monitor is added. There are no gaps and no enlarged frames.
*   **Cons**: above scale 1 a whole unit covers more than one pixel. Windows has no shared logical space when scales differ.
*   **Reason for rejection**: Pixel-exact selection, the colour picker and the ruler would lose precision, and the meaning of `PhysRect` would change on every platform.

### Monitor in use (Decision 2)

#### A question on the `HoverSource` port

Add one method that returns the ID of the monitor in use.

*   **Pros**: no new port, and a small change in adapters that already talk to the desktop.
*   **Cons**: it returns only an ID. Window placement keeps its own lookup.
*   **Reason for rejection**: Two sources would have to agree on monitor positions, and the countdown, saved areas and unplugged-monitor check would each need a separate fix.

#### A mark on the captured frame

Add a `focused` flag to `Monitor`, filled in during a capture.

*   **Pros**: no new port and no extra call. The answer always matches the frames.
*   **Cons**: there is no answer without a capture.
*   **Reason for rejection**: The countdown, saved areas and the unplugged-monitor check would each still need their own list.

### Saved custom area (Decision 3)

#### Desktop pixels with a remembered layout

Keep the four numbers, and move the area when its monitor has moved.

*   **Pros**: the Settings page does not change.
*   **Cons**: the setting holds a hidden value, and the numbers shown can differ from the place captured.
*   **Reason for rejection**: A settings file edited by hand would no longer match its remembered layout, and the user could not see why.

#### A new settings version with its own type

Store the monitor and rectangle as one value, and move the settings version from 2 to 3 with a migration.

*   **Pros**: 0.6.0 could not misread a monitor's area as desktop pixels.
*   **Cons**: a migration through the defaults and every workflow.
*   **Reason for rejection**: 0.6.0 starts from its defaults when the file is newer, so going back would lose every setting.

#### No change to the setting

*   **Pros**: no change to Settings.
*   **Cons**: the area moves when the largest scale changes.
*   **Reason for rejection**: B14 would stay open for every monitor that is not at the desktop's origin.

## Non-Functional Requirements

*   **Speed**: hotkey to overlay must stay under 120 ms. The region session never waits for `in_use`: if there is no answer when the frames arrive, it uses the fallback order. "Capture active monitor" waits at most 500 ms.
*   **Memory**: a region capture must not use more memory than before, measured before and after phases 1 and 2. On mixed scales, frames of lower-scale monitors get smaller. The joined picture is as wide as today, because the gap replaces enlarged pixels.
*   **Privacy**: the settings file, and any backup made from it, gains a monitor ID. It is not sent anywhere.
*   **Security**: nothing new is read from the network or from other users. The KWin call is a read on the session bus.
*   **Accessibility**: the two new dropdowns in Settings work from the keyboard and have labels, as the others there do.
*   **Compatibility**: the settings version does not change. Settings files work in both directions between this release and 0.6.0, with the limit in Decision 3.
*   **Logging**: the adapters log each monitor's ID, pixel rectangle, scale and logical rectangle at debug level once per capture, so a report from a user shows the layout.

## Additional Resources

*   [Architecture](../docs/ARCHITECTURE.md): §1.2, §2, §2.1, §2.3, §3, §4.4, §5, §6
*   [Glossary](../docs/GLOSSARY.md)
*   [ADR 016](../docs/adr/016-screen-stream.md) (the Windows screen reference, B20), [ADR 017](../docs/adr/017-presenters-in-ui.md), [ADR 018](../docs/adr/018-unsupported-not-capabilities.md), [ADR 019](../docs/adr/019-wayland-degradation.md) (desktops without layer-shell, B32), [ADR 021](../docs/adr/021-seam-rule.md), [ADR 024](../docs/adr/024-ports-crate-and-core-purity.md), [ADR 030](../docs/adr/030-macos.md)

## Future Improvements

*   Record one video across monitors.
*   A setting for the monitor that toasts open on.
*   Ask GPUI for a way to name the output of a fullscreen window, so that every monitor is covered on GNOME (B32).
*   Crop from the frames instead of one joined picture, to bring region captures under the memory budget.

## Bug checklist

*Reproduced* means it was seen in an isolated session. *Code only* means it was traced in the source and not run. A box is ticked only when the fix is verified on the affected platform (goal 4). When a bug is fixed, add the evidence after it: the test name or script command, the commit and the result.

### A. Displays are guessed from geometry

- [x] **B1** Region overlays open on swapped monitors on sway. *(reproduced)* `crates/laqta-ui/src/overlay.rs:138` **Fixed.** `scripts/multimon-sway.py ... --launches 30 --check overlay`: `overlay:output` is wrong in 0 of 30 launches on each of `same`, `mixed` and `three`. Before, 13 of 30 on `same` (debug build, 2026-12-20, on top of 569e72c).
- [x] **B4** The recording countdown opens on a different monitor from the area, on Wayland. *(reproduced)* `crates/laqta-ui/src/recording_bar.rs:256` **Fixed.** `record:countdown` passes on both outputs of `same`, `above` and `offset` (debug build, 2026-12-20, on top of 569e72c).
- [ ] **B19** Windows, mixed DPI: the recording bar, countdown and corner marks open on the wrong monitor. *(code only)* `crates/laqta-ui/src/placement.rs:37` **Fixed, not verified**: unit tests of `window_rect`; not run on this platform.
- [ ] **B21** Windows: two overlays swap with three mixed-DPI monitors whose logical positions coincide. *(code only)* `crates/laqta-ui/src/presenters/monitor_placement.rs:121` **Fixed, not verified**: unit tests of `pair` and `display_keys_are_the_ones_gpui_makes`; not run on this platform.
- [ ] **B26** macOS: overlays swap when a monitor is left of or above the main one. *(code only)* `crates/laqta-ui/src/presenters/monitor_placement.rs:121` **Fixed, not verified**: unit tests of `pair`; not run on this platform.
- [ ] **B27** macOS: the recording bar, countdown and marks are misplaced on a second display. *(code only)* `crates/laqta-ui/src/recording_bar.rs:508` **Fixed, not verified**: unit tests of `window_rect`; not run on this platform.
- [ ] **B32** GNOME: fallback overlay windows are not tied to their monitors. *(code only)* `crates/laqta-ui/src/overlay.rs:188` **Fixed, not verified on GNOME.** On sway with `LAQTA_NO_LAYER_SHELL=1`, each of two fallback windows shows the output it is moved to; before, the two pictures were swapped (2026-12-20, 5f2ac0b).

### B. Two scales are mixed up

- [x] **B6** A pinned full-screen capture opens at about half size at scale 1.25. Also with one monitor. *(reproduced)* `crates/laqta-ui/src/pin_window.rs:26` **Fixed** on sway. A full-screen pin fills its monitor at scale 1, 1.25 and 2, and beside a monitor of another scale. Before, 1001x563 of 2048x1152 at 1.25; now 2019x1136 (debug build, 2026-12-20, 990bab8). With two scales sway can place it before its size is known, and it then hangs over the edge (49 px on 1.25 beside 1): Wayland gives a window no way to move itself.
- [x] **B10** The overlay is zoomed, or covers only part of the screen, on the lower-scale monitor. *(reproduced)* `crates/laqta-ui/src/overlay.rs:501` **Fixed.** `overlay` passes on every output of `mixed`, `fractional`, `left` and `three` (debug build, 2026-12-20, 990bab8).
- [x] **B11** A drag on or across the lower-scale monitor selects the wrong area. *(reproduced)* `crates/laqta-ui/src/overlay.rs:444` **Fixed.** `region` passes pixel for pixel on every output of all eight layouts (debug build, 2026-12-20, 990bab8). A drag across scales: unit test `a_pointer_is_read_at_the_scale_of_the_monitor_under_it`.
- [x] **B12** A recording on the lower-scale monitor holds the wrong area. *(reproduced)* `crates/laqta-platform-linux/src/stream/pipewire_frames.rs:265` **Fixed.** `record:pixels` passes on every output of `mixed`, `fractional`, `left` and `three` (debug build, 2026-12-20, 990bab8).
- [x] **B33** Wayland (wlroots): an area on a rotated monitor cannot be recorded; it ends with "the area is not on the shared screen (1920x1080)". Found by the `rotated` layout, also before phase 1. *(reproduced)* `crates/laqta-platform-linux/src/stream/pipewire_frames.rs:265` **Fixed.** `record` passes on both outputs of `rotated` (debug build, 2026-12-20, 990bab8).
- [x] **B13** A capture of the lower-scale monitor is upscaled (1920x1080 saved as 3840x2160). *(reproduced)* `crates/laqta-platform-linux/src/wayland/capture_wayshot.rs:82` **Fixed.** `active:pixels` passes on every output of all eight layouts (debug build, 2026-12-20, 990bab8).
- [x] **B14** A saved custom region moves when a monitor with a higher scale is connected. *(reproduced)* `crates/laqta-domain/src/capture.rs:32` **Fixed.** An area on the second output of `same` and `mixed` holds the same pixels after that output moves, and on both outputs of `same` after a scale 2 output is added (debug build, 2026-12-20, 990bab8). `a_custom_area_on_a_monitor_follows_that_monitor_when_it_moves`.
- [x] **B15** At scale 1.5 a 2560x1440 capture is 2560x1441. Also with one monitor. *(reproduced)* `crates/laqta-platform-linux/src/wayland/layout.rs:25` **Fixed.** `active:pixels` on `fractional` gives 2560x1440; before, 2560x1441 (debug build, 2026-12-20, 990bab8).
- [ ] **B24** Windows, mixed DPI: a pin opens at the wrong size when another window is on the other monitor. *(code only)* `crates/laqta-ui/src/pin_window.rs:26` **Fixed, not verified**: not run on this platform. The same code as B6.
- [ ] **B28** macOS, mixed scale: a drag across displays selects the wrong area. *(code only)* `crates/laqta-ui/src/overlay.rs:444` **Fixed, not verified**: unit test `a_pointer_is_read_at_the_scale_of_the_monitor_under_it`; not run on this platform.

### C. Nothing says which monitor the user is on

- [x] **B2** "Capture active monitor" takes the first output when no window is focused. *(reproduced)* `crates/laqta-app/src/dispatcher.rs:549` **Fixed.** `active:output` passes on every output of all eight layouts (debug build, 2026-12-20, on top of 569e72c).
- [x] **B3** On Wayland, toasts open on an arbitrary monitor. *(reproduced)* Seen on 0.6.0; the code has not changed since. `crates/laqta-ui/src/toast.rs:23` **Fixed** on sway. `toast` passes on every output of all eight layouts (debug build, 2026-12-20, on top of 569e72c).
- [x] **B9** The toolbar and magnifier can open on a monitor without the pointer. *(reproduced)* `crates/laqta-domain/src/region.rs:360` **Fixed.** `overlay:start` passes on every output of `same`, `above`, `offset` and `rotated` (debug build, 2026-12-20, on top of 569e72c). On mixed scales B10 hides the result until phase 2.

### D. X11 looks like one large display

- [x] **B17** The recording bar opens below the shorter monitor, where nothing shows it. *(reproduced)* `crates/laqta-ui/src/presenters/monitor_placement.rs:248` **Fixed.** Xvfb, two monitors in one 4480x1440 screen, at 96 and 144 dpi: the bar is inside its monitor. Before, it opened at y=1068 of 1080 (debug build, 2026-12-20, 5f2ac0b).
- [x] **B18** Toasts and the tray menu can fall in the same hidden area, and the actions toolbar straddles two monitors. *(reproduced)* Seen as window positions on one 4480x1440 X11 screen. `crates/laqta-ui/src/placement.rs:43` **Fixed.** Same runs: the toast, the tray menu and the actions toolbar are each inside one monitor. Before, the toolbar lay across both.
- [x] **B31** HiDPI: the second monitor may get no overlay. *(code only)* One test did not settle it. `crates/laqta-platform-linux/src/x11/capture.rs:62` **Fixed.** Reproduced at 144 dpi: the second overlay opened at x=2882, not 1920. Now each monitor has its own overlay, 2 px to the right, which GPUI's X11 backend adds to every window, before and after.

### E. An adapter breaks its contract

- [x] **B5** Recording an area across two monitors fails on Wayland instead of recording the larger part. *(reproduced)* `crates/laqta-platform-linux/src/stream/mod.rs:60` **Fixed.** `record:across` and its message pass on `same`, `above` and `offset` (debug build, 2026-12-20, on top of 569e72c). On `rotated` B33 stops it.

### F. Separate local faults

- [x] **B7** Clicking a window that hangs off the desktop edge also captures what is beside it. Also with one monitor. *(reproduced)* `crates/laqta-domain/src/region.rs:760` **Fixed.** A click on a window 300 px past the left edge gives 500x600; before, 800x600 (sway, 2026-12-20, 5f2ac0b). `a_clicked_window_that_hangs_off_the_desktop_is_cut_and_not_moved`.
- [x] **B8** A second size label shows on the monitor to the right while a rectangle is drawn. *(reproduced)* `crates/laqta-ui/src/overlay.rs:624` **Fixed.** A drag across `same` draws one label; before, two (sway, 2026-12-20, 5f2ac0b). `the_badge_stays_on_the_part_of_the_selection_the_screen_shows`.
- [x] **B16** Stacked monitors: the size label is missing when the selection crosses them. *(reproduced)* `crates/laqta-ui/src/presenters/capture_toolbar.rs:192` **Fixed.** A drag across `above` draws one label, on the part the upper output shows (sway, 2026-12-20, 5f2ac0b). The test of B8 covers stacked monitors.
- [ ] **B20** Windows: FFmpeg recordings of a rotated monitor are sideways and cropped. *(code only)* `crates/laqta-platform-windows/src/stream.rs:98` **Fixed, not verified**: unit tests of each rotation and of the FFmpeg arguments; not run on a rotated monitor. In the source of the FFmpeg Laqta downloads (b204e94e90) `ddagrab` copies the picture unturned and turns only the pointer to match it.
- [ ] **B22** Windows: the first pen stroke on a second monitor is lost. *(code only)* `crates/laqta-ui/src/overlay.rs:254` **Fixed, not verified**: `focus_loss_mid_stroke_drops_it_and_frees_the_press` covers a press in one window while another loses activation; not run with a pen.
- [ ] **B23** Windows: one rotated monitor turns off HDR tone mapping on every monitor. *(code only)* `crates/laqta-platform-windows/src/capture_dxgi.rs:85` **Fixed, not verified**: `a_turned_output_is_taken_through_windows_graphics_capture`. The capture itself has no test, as it needs DXGI and a rotated HDR monitor.
- [ ] **B25** Windows, mixed DPI: pop-ups open a few pixels off, because one correction is shared by all monitors. *(code only)* `crates/laqta-ui/src/popup.rs:22` **Fixed, not verified**: `each_scale_keeps_its_own_drift`; not run on this platform.
- [ ] **B29** Windows and macOS: Monitor test covers only the primary monitor. *(code only)* `crates/laqta-ui/src/tools_window.rs:275` **Fixed, not verified**: no test, as it needs two displays.
- [x] **B30** "Last recording area" keeps failing after its monitor is unplugged. *(code only)* `crates/laqta-app/src/recording/mod.rs:415` **Fixed.** Recording again after the monitor of the last area is turned off opens the overlay; before, "the area is not on one monitor" (sway (debug build, 2026-12-20, 990bab8)). `a_last_recording_area_on_a_monitor_that_is_gone_asks_for_a_new_one`.

## Detailed Implementation Plan

A *check* is a unit test, a contract test or a script run. Every phase is done when:

1.  each bug it fixes has a check that fails on the code before it, or, for a *code only* bug with no testable rule, a written reason in the checklist;
2.  the commands in the [Verification Plan](#verification-plan) pass for that phase;
3.  the bug checklist holds the evidence, and only verified bugs are ticked.

Each phase lists anything more it needs.

### Phase 1: Monitors port and matching by identity

Fixes and verifies B1 to B5 and B9. Fixes B19, B21, B26 and B27, with a platform run pending.

X11 keeps its present placement path until phase 4.

| File | Type | Change and reason |
| - | - | - |
| `scripts/multimon-sway.py` | New | The multi-monitor check, specified under [Test script](#test-script). It is written first, so that each fix has a check that fails before it. The scripts used for the bug hunt were never committed. |
| `scripts/bench-sway.sh` | Modify | Move the session setup (scratch home, runtime folder, keyring, D-Bus) to a file both scripts use. Add a two-output mode. |
| `ci/sway.conf` | Modify | `output HEADLESS-1 resolution 1920x1080 position 0 0 scale 1` and `output HEADLESS-2 resolution 3840x2160 position 1920 0 scale 2`, so the Wayland contract tests in CI run on mixed scales. |
| `.github/workflows/ci.yml` | Modify | Start sway with `WLR_HEADLESS_OUTPUTS=2`, and export `SWAYSOCK` so the tests reach sway's `in_use`. |
| `crates/laqta-ports/src/monitors.rs` | New | The `Monitors` trait, `MonitorLayout` and `LogicalRect`, as in the Technical Plan. One shared function gives the fallback order: primary, then first by position. |
| `crates/laqta-ports/src/lib.rs` | Modify | Export the new module. |
| `crates/laqta-ports/src/fakes.rs` | Modify | `FakeMonitors`, with a list and a monitor in use that a test can set. By default both answer `Unsupported`. |
| `crates/laqta-platform-linux/src/wayland/monitors.rs` | New | `list` from the compositor's outputs. `in_use` from sway's focused output, or from KWin's `activeOutputName` (D-Bus name `org.kde.KWin`, path `/KWin`). `Unsupported` elsewhere, and on a KWin without that method. |
| `crates/laqta-platform-linux/src/wayland/mod.rs` | Modify | Add the module. |
| `crates/laqta-platform-linux/src/wayland/capture_wayshot.rs` | Modify | Build `Monitor` values in one function shared with `list`. `primary` is the output at the logical origin, if there is one, and no longer the first in the list. |
| `crates/laqta-platform-linux/src/wayland/capture_portal.rs` | Modify | Use the same shared function for KWin and portal frames. |
| `crates/laqta-platform-linux/src/x11/monitors.rs` | New | `list` from RandR. `in_use` is the monitor under the pointer. `logical` equals the pixel rectangle until phase 4. |
| `crates/laqta-platform-linux/src/x11/mod.rs` | Modify | Add the module. |
| `crates/laqta-platform-linux/src/x11/capture.rs` | Modify | Take its monitors from the shared list. |
| `crates/laqta-platform-linux/src/stream/mod.rs` | Modify | Before the portal opens, cut the area to the desktop and answer `Unsupported` when no single monitor holds it (§4.4). With no list, go on as today. The decision is a pure function over rectangles, with unit tests: inside one monitor, across two, off the edge with one monitor, and in a gap. |
| `crates/laqta-platform-linux/src/lib.rs` | Modify | Add the port to `LinuxPorts`. Remove the `wayland_outputs` export. |
| `crates/laqta-platform-windows/src/monitors.rs` | New | `list` from the function that already describes a monitor for captures. `logical` is the pixel origin and size over the monitor's own scale, as GPUI places windows. `in_use` is the monitor under the pointer. |
| `crates/laqta-platform-windows/src/lib.rs` | Modify | Add the port. Remove `logical_rect`. |
| `crates/laqta-platform-macos/src/monitors.rs` | New | `list` from the active displays, with their point rectangles as `logical`. `in_use` is the display under the pointer. |
| `crates/laqta-platform-macos/src/lib.rs` | Modify | Add the port. Remove `logical_rect`. |
| `crates/laqta-app/src/dispatcher.rs` | Modify | Add `monitors` to `Ports` and its fakes. "Capture active monitor" asks for the focused window and `in_use` at once, with 500 ms for both (B2). `frames_with_monitor(ts) -> Result<(Vec<Frame>, Option<MonitorId>), AppError>` waits for the capture delay, then starts the capture and `in_use` together, and drops an answer that is not there when the frames arrive (B9). |
| `crates/laqta-app/src/region/mod.rs` | Modify | The entry points take the monitor in use and pass the centre of its frame as the starting point. |
| `crates/laqta-app/src/tool_routes.rs` | Modify | Use `frames_with_monitor` for the region picker, the colour picker and text reading. |
| `crates/laqta-app/src/scrolling.rs` | Modify | Use `frames_with_monitor` for the first pick. |
| `crates/laqta-app/src/recording/mod.rs` | Modify | Use `frames_with_monitor` for a drawn area. `largest_monitor_part` reads the port's list in place of a second screenshot. The message becomes "Only the part of the area on one monitor is recorded.", which is also true for an area that hangs off the desktop. |
| `crates/laqta-domain/src/region.rs` | Modify | `RegionConfig` gains a starting point. The pointer starts there and not at the desktop's centre. |
| `crates/laqta-ui/src/presenters/monitor_placement.rs` | Modify | `DisplayKey`, the new `pair` and `window_rect`, as in the Technical Plan. `WaylandOutput` and `wayland_scale` go, and the functions that used them take the port's layouts. |
| `crates/laqta-ui/src/placement.rs` | Modify | Find the GPUI display of a `MonitorId` by key, and fill in `Screen::uuid`. Log the warning when keys were given and none matched. |
| `crates/laqta-ui/src/overlay.rs` | Modify | `match_displays` passes the monitors' keys. |
| `crates/laqta-ui/src/recording_bar.rs` | Modify | The countdown, bar and marks use `window_rect` on Wayland, Windows and macOS (B4, B19, B27), with the area cut to the monitor it returns. `logical` stays for X11 only, and `open_scale` for X11 and for pins. |
| `crates/laqta-ui/src/toast.rs` | Modify | On Wayland, open the toast with `display_id: None` (B3). Its size does not depend on the display there, because a layer surface is placed by its anchors. Other platforms do not change. |
| `crates/laqta-ui/src/runtime.rs` | Modify | `UiServices` gains `monitors` and `display_key`, and loses `wayland_outputs` and `logical_rect`. |
| `crates/laqta-ui/src/lib.rs` | Modify | Update the exports to match. |
| `crates/laqta-ui/src/headless_tests/mod.rs` | Modify | Supply `FakeMonitors` in the test services. |
| `crates/laqta-ui/src/headless_tests/overlay.rs` | Modify | Two monitors whose displays both report 0,0: each window must show its own frame. |
| `apps/laqta/src/wiring.rs` | Modify | Pass the port to the application and the UI. Supply `display_key`, which replaces `wayland_outputs()` and `logical_rect()`. Unit tests with the fixed values from the Technical Plan. The Windows recipe is a pure function that is tested on every platform. |
| `apps/laqta/Cargo.toml` | Modify | Add `uuid` (`v5`) to the Windows target. Today only the Linux target has it. Add it to the dev-dependencies too, for the tests, and update the comment. |
| `crates/laqta-platform-linux/tests/contract.rs` | Modify | `list` and the frames agree on ID, rectangle and scale. On sway, `in_use` names an output from the list. |
| `crates/laqta-platform-windows/tests/contract.rs` | Modify | `list` and the frames agree on ID, rectangle and scale. |
| `crates/laqta-platform-macos/tests/contract.rs` | Modify | `list` and the frames agree on ID, rectangle and scale. |
| `crates/laqta-app/tests/it/dispatcher_m1.rs` | Modify | "Capture active monitor" with no focused window, for each step of the fallback order, and with a lookup that never answers. |
| `crates/laqta-app/tests/it/recording.rs` | Modify | Give the harness a monitor list. An area across monitors is clipped without a second capture. |
| `crates/laqta-app/src/region/tests.rs` | Modify | The session starts on the monitor in use, does not wait for a slow answer, and asks only after the capture delay. |
| `docs/adr/036-monitors-port.md` | New | Decisions 1, 2 and 4, with the options turned down. |
| `docs/ARCHITECTURE.md` | Modify | The port's row in §2.3, the Wayland stream beside the Windows one in §4.4, the script in §7, and ADR 036 in §9. |
| `docs/GLOSSARY.md` | Modify | "Monitors" and "Monitor in use". |

- [ ] 30 launches each on `same`, `mixed` and `three` give 0 swaps
- [ ] A toast on sway opens on the focused output, with the pointer on the other one

### Phase 2: Own pixels per monitor on Wayland

Fixes and verifies B6, B10 to B13 and B15. Fixes B24 and B28, with a platform run pending. Released together with phase 3.

First, try one `CaptureScreen` call per output on Plasma (`org.kde.KWin.ScreenShot2`). If it gives native pictures within the speed budget, KWin uses it when scales differ, and keeps `CaptureWorkspace` otherwise. If not, or if no Plasma session is available, the joined picture is split and reduced as below.

| File | Type | Change and reason |
| - | - | - |
| `crates/laqta-platform-linux/src/wayland/layout.rs` | Modify | `OutputLayout` gains `pixels: (u32, u32)`, the mode as shown, and `scale` becomes pixel width over logical width. The four steps of Decision 1, with its table as unit tests and a property test that no two rectangles overlap. Also the conversion of a logical rectangle by the monitor under its centre, and back. Replaces `to_physical` and `max_scale`. |
| `crates/laqta-platform-linux/src/wayland/capture_wayshot.rs` | Modify | Frames keep their own size. `scale_nearest` becomes a reduction that averages pixels, used only by the next file. |
| `crates/laqta-platform-linux/src/wayland/capture_portal.rs` | Modify | `split` reduces each lower-scale part to its monitor's own size. KWin frames go through the same function. |
| `crates/laqta-platform-linux/src/wayland/capture_kwin.rs` | Modify | Its test builds an `OutputLayout`, which has a new field. The per-output capture, if the trial above works. |
| `crates/laqta-platform-linux/src/wayland/monitors.rs` | Modify | Report the new rectangles, each monitor's own scale, and `room`. |
| `crates/laqta-platform-linux/src/wayland/hover_sway.rs` | Modify | Convert each window by its own monitor, with the layout from the shared function and not from sway's reported scale. |
| `crates/laqta-platform-linux/src/wayland/hover_kwin.rs` | Modify | The same conversion and the same layout. The script no longer returns a scale. |
| `crates/laqta-platform-linux/src/wayland/virtual_pointer.rs` | Modify | Convert the scrolling point back by its own monitor. |
| `crates/laqta-platform-linux/src/stream/mod.rs` | Modify | Tell the stream which monitor holds the area. |
| `crates/laqta-platform-linux/src/stream/pipewire_frames.rs` | Modify | Cut the area relative to that monitor's pixel origin. If the stream's size differs from the monitor's, scale the crop's position and size, then resample it to the area's size before it is queued, because the frame size is fixed before the stream starts (B12). Unit tests: equal sizes, and a stream at half the monitor's size. |
| `crates/laqta-ui/src/presenters/monitor_placement.rs` | Modify | Pointer to pixel, with one function for each of the two models in the Technical Plan. Unit tests: a drag into a monitor of another scale, a pointer past every monitor, and Windows monitors whose logical rectangles overlap. |
| `crates/laqta-ui/src/overlay.rs` | Modify | `to_phys` and the drawing code use them. Windows and X11 keep the present formula. |
| `crates/laqta-ui/src/recording_bar.rs` | Modify | `open_scale` is left for X11 only. |
| `crates/laqta-ui/src/pin_window.rs` | Modify | Windows, macOS and X11: size and zoom from the primary monitor's scale, where the pin opens. Wayland: set both from the window's own scale and display on its first draw (B6, B24). |
| `crates/laqta-domain/src/region.rs` | Modify | `RegionConfig` gains `monitor_scales: Vec<(PhysRect, f32)>`. `handle_size` and `grab_size` become sizes at scale 1, multiplied by the scale of the monitor chosen by the rule in the Technical Plan. The magnifier does not change: it has a fixed size already. |
| `crates/laqta-app/src/region/mod.rs` | Modify | Fill in `monitor_scales` from the frames. The full-screen outcome joins the frames with the setting. |
| `crates/laqta-domain/src/capture.rs` | Modify | `FullScreenLayout { MatchSizes, KeepPositions, SideBySide }`, default `MatchSizes`, and the field `CaptureOptions::full_screen_layout`. |
| `crates/laqta-domain/src/geometry.rs` | Modify | `full_screen_places(own: &[PhysRect], room: &[PhysRect], layout) -> Vec<PhysRect>`, a pure function. Unit tests: the three images in Decision 4, three monitors, stacked monitors, and equal scales, where all choices give the same result. |
| `crates/laqta-imaging/src/compose.rs` | Modify | `compose_placed(frames, places)` draws each frame into its place, with the nearest pixel where the size differs, as today. `compose_monitors` calls it with the frames' own rectangles. |
| `crates/laqta-app/src/dispatcher.rs` | Modify | "Capture entire screen" works out the places when the frames' scales differ, and passes them on with the frames in a new `CaptureImage` variant. |
| `crates/laqta-app/src/task/mod.rs` | Modify | The new `CaptureImage` variant: frames with the place of each. |
| `crates/laqta-app/src/task/encode.rs` | Modify | Join that variant with `compose_placed`. |
| `crates/laqta-app/src/task/run.rs` | Modify | The same, in `compose`. |
| `crates/laqta-ui/src/settings_window.rs` | Modify | A dropdown "Full screen with different scales" on the capture page, with the three choices of Decision 4. Shown on Wayland and macOS only. |
| `crates/laqta-ui/src/headless_tests/settings.rs` | Modify | Choose a layout, save, and reopen. |
| `crates/laqta-platform-macos/src/monitors.rs` | Modify | Report `room`. |
| `crates/laqta-app/src/region/tests.rs` | Modify | Crops on two monitors with different scales, with and without the gap. |
| `docs/adr/030-macos.md` | Modify | Two lines: ADR 036 applies the same layout rule on Wayland, and full-screen captures now fill the gap by default. |

- [x] "Capture entire screen" on `mixed` gives the same image as 0.6.0 with the default setting, and the two sizes in Decision 4 with the others (2026-12-20: 7680x2160, 7680x2160 and 5760x2160, pixel for pixel)
- [x] The release waits for phase 3 (both are on one branch)

### Phase 3: Saved areas name their monitor

Fixes and verifies B14 and B30. Released together with phase 2.

| File | Type | Change and reason |
| - | - | - |
| `crates/laqta-domain/src/capture.rs` | Modify | `custom_region_monitor: Option<String>` beside `custom_region`. `custom_region` does not change. |
| `crates/laqta-domain/src/geometry.rs` | Modify | `resolve_area(area: PhysRect, monitor: Option<&str>, monitors: &[Monitor]) -> Result<PhysRect, AreaError>`, with `AreaError { MonitorMissing, Outside }`, and `on_monitors(rects, monitors) -> Vec<PhysRect>` for remembered areas. With no monitor named, the area is returned as it is. Unit tests for each case in Decision 3. |
| `crates/laqta-domain/src/settings.rs` | Modify | The empty-area repair also clears the monitor. A test that a file from 0.6.0 loads with the area unchanged and no monitor. `SETTINGS_VERSION` stays at 2. |
| `crates/laqta-app/src/dispatcher.rs` | Modify | Resolve the area against the frames' monitors before the crop, with the two messages of Decision 3. The last region keeps only the rectangles that are on a monitor, and counts as none when none is left. |
| `crates/laqta-app/src/recording/mod.rs` | Modify | Resolve a custom area against the port's list, because there are no frames here. If the list fails and the area names a monitor, stop with "Couldn't read the monitors". A last recording area on no monitor counts as none. |
| `crates/laqta-ui/src/presenters/settings_form.rs` | Modify | Read and write the monitor beside the four numbers. The numbers keep their format. With the numbers empty, the monitor is not saved. |
| `crates/laqta-ui/src/presenters/settings_reset.rs` | Modify | Show the new value, and reset both parts together. |
| `crates/laqta-ui/src/settings_window.rs` | Modify | A dropdown "Monitor for the custom area" above "Custom area": "Whole desktop", each connected monitor by name (with its ID when two names are equal), and a saved one that is missing, marked "not connected". If the list fails, only "Whole desktop" and the saved one are shown. With no area saved, it starts on the first monitor by position. Changing it leaves the numbers alone. |
| `crates/laqta-ui/src/headless_tests/settings.rs` | Modify | Choose a monitor, save, and reopen. |
| `crates/laqta-app/tests/it/dispatcher_m1.rs` | Modify | The area follows its monitor, and a missing monitor gives the message. |
| `crates/laqta-app/tests/it/recording.rs` | Modify | The area follows its monitor, a missing monitor gives the message, and a last area whose monitor is gone asks for a new one. |

- [x] An area saved for the left monitor of `same` is captured in the same place after a scale 2 output is added
- [x] The release notes ask Wayland users with mixed scales to set their area again (text below)

### Phase 4: X11 placement and scale

Fixes and verifies B17 and B18. B31 is reproduced first: it is then fixed and verified, or closed with the evidence that it does not happen.

| File | Type | Change and reason |
| - | - | - |
| `crates/laqta-platform-linux/src/x11/monitors.rs` | Modify | Report the scale GPUI uses, read in the same order: `GPUI_X11_SCALE_FACTOR`, `Xft.dpi`, then the RandR guess. `logical` is the pixel rectangle over that scale. |
| `crates/laqta-platform-linux/src/x11/capture.rs` | Modify | Only if B31 reproduces: frames carry the same scale. |
| `crates/laqta-ui/src/placement.rs` | Modify | `home` replaces `main_display`, as in the Technical Plan. |
| `crates/laqta-ui/src/chrome.rs` | Modify | `centered` uses `Home::work`. Its callers do not change. |
| `crates/laqta-ui/src/tray_popup.rs` | Modify | Place the tray menu in `Home::work`. |
| `crates/laqta-ui/src/actions_toolbar.rs` | Modify | Place the toolbar in `Home::work`. |
| `crates/laqta-ui/src/toast.rs` | Modify | Place toasts and the restart offer in `Home::work` (not on Wayland, see phase 1). `has_work_area` decides whether room is left for a panel. |
| `crates/laqta-ui/src/pin_window.rs` | Modify | Take the zoom limit from `Home::work`. |
| `crates/laqta-ui/src/recording_bar.rs` | Modify | X11 uses `window_rect` like the other platforms. `logical`, `logical_from` and `open_scale` go. |
| `crates/laqta-ui/src/presenters/monitor_placement.rs` | Modify | Unit tests with a shorter monitor beside a taller one. |

- [x] On Windows and macOS, windows still stay clear of the taskbar and the Dock: `home` returns `visible_bounds()` there (read in the source, not run)

### Phase 5: Separate local faults

Fixes and verifies B7, B8 and B16. Fixes B20, B22, B23, B25, B29 and B32, with a platform run pending. Each bug is its own commit, so an unverified fix can be reverted alone.

**B20.** For an output shown as W x H and an area `x, y, w, h` from its top-left corner as shown, `ddagrab` needs the area in the unrotated picture, and the result must be turned:

| DXGI rotation | Offset | Size | Filter after `format=bgra` |
| - | - | - | - |
| 90 | `y, W - x - w` | `h x w` | `transpose=1` |
| 180 | `W - x - w, H - y - h` | `w x h` | `hflip,vflip` |
| 270 | `H - y - h, x` | `h x w` | `transpose=2` |

These follow from DXGI's definition of the rotation and have not been run on a rotated monitor. Before this is merged, check in the source of the FFmpeg version Laqta downloads that `ddagrab` does not turn the picture itself.

| File | Type | Change and reason |
| - | - | - |
| `crates/laqta-domain/src/region.rs` | Modify | A clicked target is cut to the desktop (B7). A drawn area is still moved inside, as today. |
| `crates/laqta-ui/src/overlay.rs` | Modify | Only the monitor with the toolbar draws the size label (B8). A lost activation passes the window's index (B22). A fallback window takes the frame of the display it landed on (B32). |
| `crates/laqta-ui/src/overlay_tools.rs` | Modify | `press_lost` ignores a press that began in another window (B22). |
| `crates/laqta-ui/src/presenters/capture_toolbar.rs` | Modify | Place the label on the part of the selection that the monitor shows (B16). |
| `crates/laqta-ports/src/recording.rs` | Modify | `OsScreen::Windows` gains `unrotated: Option<Unrotated>`, with `Unrotated { x, y, width, height, turn }` and `turn` one of `Quarter`, `Half` and `ThreeQuarters`. `None` for a monitor that is not rotated. The present fields keep their meaning (B20). The application still does not read it. |
| `crates/laqta-platform-windows/src/stream.rs` | Modify | Read the rotation from DXGI and fill in `unrotated`. The table above is a pure function with a unit test per rotation. |
| `crates/laqta-media/src/argv.rs` | Modify | `ddagrab` uses `unrotated` when it is there, and `input_filters` adds the filter. `gdigrab` does not change. Tests with the exact arguments for 90, 180 and 270 degrees, on the `-vf` path and on the `-filter_complex` path of a second GPU. |
| `crates/laqta-media/src/media.rs`, `crates/laqta-media/src/process.rs` | Modify | Update test values for the new field. |
| `crates/laqta-platform-windows/src/capture_dxgi.rs` | Modify | Take a rotated monitor through `wgc::still::capture_monitor`, with its HDR white level when it has one, and keep the others on DXGI (B23). `Captured` says which frames were taken this way. If that capture fails, the whole function fails, as today, and every monitor goes through Windows.Graphics.Capture. |
| `crates/laqta-platform-windows/src/lib.rs` | Modify | Do not take a frame again that already came from Windows.Graphics.Capture. |
| `crates/laqta-ui/src/popup.rs` | Modify | Keep one correction per scale (B25). `placed(bounds, scale)` takes the scale of the monitor the window opens on. `open` finds it from `display_id`, else from the primary monitor, so its callers do not change. The overlay passes its own. `observe` uses the window's scale. A scale not seen before starts at today's value. |
| `crates/laqta-ui/src/tools_window.rs` | Modify | On Windows and macOS, Monitor test opens one window per GPUI display. They share the colour step, so a click changes all, and closing one closes all (B29). Linux keeps one window. |
| `crates/laqta-ui/src/headless_tests/overlay.rs` | Modify | The label on one monitor only, and a press that survives a change of window. |

- [x] The release notes name the fixes that were not run on their platform (text below)

### Release notes text

> **Several monitors.** Screenshots and recordings now use each monitor's own pixels, so a scale 1 monitor beside a scale 2 one is no longer enlarged. "Full screen with different scales" under Capture in Settings chooses how "Capture entire screen" joins them. A custom area can belong to a monitor and moves with it.
>
> **Wayland with monitors of different scales:** check your custom area under Capture in Settings. One saved by 0.6.0 can now name another place.
>
> **Please report problems with these fixes, which have not been tried on the hardware they are for:** on Windows, the recording bar and overlays with mixed DPI, pins and pop-ups with mixed DPI, recording a rotated monitor, HDR beside a rotated monitor, the first pen stroke on a second monitor, and the monitor test on every monitor. On macOS, overlays, recording windows and drags across displays, and the monitor test. On GNOME, overlays on two monitors.

### Verification Plan

| Step | Command | Where | When |
| - | - | - | - |
| Build | `cargo build --locked -p laqta` | Linux | Every phase |
| Unit tests | `cargo nextest run --workspace` | Linux | Every phase |
| Contract tests | `LAQTA_CONTRACT=1 cargo nextest run -p laqta-platform-linux`, once in headless sway and once in Xvfb. Without the variable they are skipped and still pass | Linux, CI | Every phase |
| Lint | `cargo fmt --check` and `cargo clippy --workspace --all-targets -- -D warnings` | Linux | Every phase |
| Architecture | `cargo xtask check-deps` and `cargo xtask check-deps --self-test` | Linux | Every phase |
| Windows and macOS code | CI jobs `lint-windows`, `test-windows` and `test-macos`. Linux does not build this code. Read the macOS result itself: that job does not fail the workflow | CI | Every phase |
| Multi-monitor runs | `scripts/multimon-sway.py <laqta binary> <layout>` | Linux | Phases 1, 2, 3 and 5 |
| X11 runs | As below | Linux | Phase 4 |

#### Test script

`scripts/multimon-sway.py <laqta binary> <layout> [--launches N] [--check NAME]` starts headless sway with one output per monitor, in a scratch home and runtime folder, so the user's settings and session are never touched.

*   **Wallpaper**: a different picture per output, in which every pixel's colour depends on its output and position. A wrong monitor or a shifted area then shows as a difference.
*   **Expected picture**: `grim -o <output>` for each output, cropped by the script. This is the native picture also at fractional scales.
*   **Pointer and keys**: `swaymsg seat - cursor` and `wtype`. If a headless seat does not take the pointer, use a virtual pointer client.
*   **Recording**: `xdg-desktop-portal-wlr` with a fixed output and no chooser, so nobody has to answer.
*   **Checks** (`--check`, all by default): `overlay` (each window shows its own output), `region`, `active`, `fullscreen`, `toast`, `record`.
*   **Tolerance**: screenshots must match exactly in size and position. Recordings may differ by 2 pixels in position, and in colour by what the encoder changes.
*   **Exit code**: 0 when all pass, 1 when a check fails, 2 when a program is missing.

#### Test layouts

| Name | First output | Second output | Third output |
| - | - | - | - |
| `same` | 1920x1080 at 1, 0,0 | 1920x1080 at 1, 1920,0 | |
| `mixed` | 1920x1080 at 1, 0,0 | 3840x2160 at 2, 1920,0 | |
| `fractional` | 2560x1440 at 1.5, 0,0 | 1920x1080 at 1, 1707,0 | |
| `rotated` | 1920x1080 at 1, 0,0 | 1920x1080 at 1, turned 90, 1920,0 | |
| `left` | 3840x2160 at 2, 0,0 | 1920x1080 at 1, -1920,0 | |
| `above` | 1920x1080 at 1, 0,0 | 1920x1080 at 1, 0,-1080 | |
| `offset` | 1920x1080 at 1, 0,0 | 1920x1080 at 1, 1920,300 | |
| `three` | 1920x1080 at 1, 0,0 | 1920x1080 at 1, 1920,0 | 3840x2160 at 2, 3840,0 |

Expected results:

| Phase | Layouts with one scale | Layouts with mixed scales (`mixed`, `fractional`, `left`, `three`) |
| - | - | - |
| 1 | All checks pass | `overlay` shows the right output, and `active` picks the right one. `toast` passes. `region`, `record` and the size of `active` still fail (B10 to B13) |
| 2, 3 and 5 | All checks pass | All checks pass |

#### X11 runs

Xvfb with one 4480x1440 screen, split with `xrandr --setmonitor` into 1920x1080 at 0,0 and 2560x1440 at 1920,0. Run it once at 96 dpi and once with `Xft.dpi: 144` set through `xrdb`. Expected: the recording bar, toasts, tray menu and actions toolbar are each fully inside one of the two monitors, and at 144 dpi each monitor gets its own overlay (B31).

#### Other checks

**Unit tests**: each phase adds one for every conversion or placement rule it adds or changes, in `monitor_placement`, `layout.rs`, `domain::geometry` or `domain::region`.

| Bug | Unit test to add |
| - | - |
| B7 | A clicked window that hangs off the right edge is cut, and keeps its left edge |
| B8, B16 | One label for a selection across two monitors, side by side and stacked, inside the part shown |
| B22 | A press in window 1 survives window 0 losing activation |
| B23 | None: needs DXGI. Write that in the checklist |
| B25 | A correction measured at scale 1.5 does not move a window at scale 1 |
| B29 | None: needs two displays. Write that in the checklist |
| B32 | Two fallback windows that report swapped displays each get the right frame |

**Speed and memory**: `scripts/bench-sway.sh <laqta binary> <label>` in its two-output mode, with two 4K outputs, before and after phases 1 and 2. No build, test or other Laqta instance runs at the same time. Pass: the overlay opens in under 120 ms after the action starts, and peak memory is not higher than before. The script starts the capture with `--action`, so it does not time the hotkey itself.

*Result, 2026-12-20, release builds of da366c5 and 990bab8, two 4K outputs, four alternating runs of 12 overlays each:* no change. Windows built in 148 ms before and 150 ms after, first frame in 218 ms both (means of the runs' medians), peak memory 1.8 to 2.1 GB before and 2.0 to 2.1 GB after. **The 120 ms limit is not met with two 4K outputs, before or after this work.** `bench-sway.sh` gives no repeated overlays with two outputs, because its Escape does not reach them, so these overlays were ended by a drag.

**By hand, on the author's desktop** (two monitors at 1.25, so this does not test mixed scales), after phases 1 and 2:

*   a region capture on each monitor: the image holds the selected area;
*   a recording of an area across both: the larger part is recorded, with the message;
*   a toast with focus on an empty workspace: it opens on that workspace's monitor.

#### What cannot be verified yet

| Platform | Bugs | What is needed |
| - | - | - |
| Windows | B19 to B25, B29 | A Windows session with two monitors, mixed DPI, and one rotated. CI has no such setup |
| macOS | B26 to B29 | A Mac with two displays |
| GNOME | B32 | A GNOME session with two monitors |
| KDE | The KWin paths of phases 1 and 2 | A Plasma session with mixed scales |

These fixes are merged and released when their unit tests pass. The bugs stay unticked, with the note "fixed, not verified", until someone has run them there (Q1).
