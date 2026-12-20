# ADR 036: Monitors port and per-monitor pixels

Status: accepted (2026-12-19). Decision 1 is built in phase 1 of `specs/multi-monitor.md`, and decisions 2 and 3 in phase 2.

**Context.** Laqta guesses which display is which from its geometry. GPUI reports every display at 0,0 on sway and macOS. On Windows, two displays with different scales can have overlapping logical positions. So overlays swap, and windows open on the wrong monitor.

On Wayland, frames use one scale for the whole desktop, the largest. The overlay and the recorder convert with one window's or stream's own scale, so areas land in the wrong place when scales differ. Nothing says which monitor the user is on. Without a focused window or a pointer position, code takes the first output in a list, or the centre of the desktop.

**Decision.**

1. **A `Monitors` port (phase 1).** One new port in `laqta-ports` lists the monitors: ID, name, pixel rectangle, scale and primary. It also names the monitor in use. Every platform has an adapter. The dispatcher, Region session and Recording session tests use its fake (ADR 021). The port adds no capability flag and no GPUI or OS type (ADR 018).
   - "In use" has one meaning per platform. On sway and KWin it is the focused output. On Windows, X11 and macOS it is the monitor under the pointer. Other desktops answer `Unsupported`.
   - When `in_use` fails, is unsupported or is late, the caller takes the primary monitor. If there is none, it takes the first by position: smallest x, then smallest y. Wayland names no primary, so its adapters mark the output at the logical origin, or none. The result does not depend on list order.

2. **Each monitor keeps its own pixels on Wayland (phase 2).** The Wayland adapters follow the rule ADR 030 sets for macOS, with one rounding correction. In order:
   - **Size.** The mode, with width and height swapped when the monitor is turned by 90 or 270 degrees. Never worked out from logical units.
   - **Scale.** Pixel width over logical width, taken to the nearest step of 1/120 when both logical sides agree with that step, because compositors round logical sizes. Every Wayland adapter takes it from one function.
   - **Origin.** The logical origin times the largest scale among the monitors, rounded.
   - **Correction.** An origin takes the far edge of a monitor it touches in the logical layout, if that monitor's pixels fill its logical size at the largest scale to within one logical pixel. This removes rounding error only. It never closes a real gap.

   Conversion is per monitor. A rectangle takes the scale of the monitor under its centre, as on macOS. No frame is enlarged, and no two monitor rectangles overlap, so a pixel names one monitor.

3. **A setting for full-screen captures with mixed scales (phase 2).** "Capture entire screen" has three layouts, chosen in Settings. "Match sizes" is the default. It enlarges lower-scale monitors to the largest scale, as 0.6.0 does on Wayland. "Real size, keep positions" places each monitor at its own pixel position. "Real size, side by side" does the same, then removes every row and column that no monitor covers. Only the joined picture changes. Frames, selections, recordings and captures of one monitor keep their own pixels. The overlay's full-screen command uses the setting. A region drawn by hand does not. If the monitor list cannot be read, the picture is joined as "Real size, keep positions".

   `MonitorLayout` carries `room`, the monitor's rectangle at the largest scale. Decision 2 leaves exactly that much space, so "Match sizes" needs no layout of its own. On Windows and X11, `room` equals the pixel rectangle, so all three choices give the same image.

**Rejected.**

- *One desktop scale for all monitors (decision 2).* Keep enlarging lower-scale monitors, and fix the code that converts with the wrong number. This changes the fewest files, and the pixel space has no gaps. But captures are not native without a second resize, and Wayland would keep a different rule from macOS. Frames also stay enlarged in memory.
- *The compositor's logical units (decision 2).* Store selections in logical units, and draw each crop at the highest scale it touches. A saved area then stays put when a monitor is added. But above scale 1 one unit covers more than one pixel, and Windows has no shared logical space when scales differ. Pixel-exact selection, the colour picker and the ruler would lose precision. `PhysRect` would change meaning on every platform.
- *A question on `HoverSource` (decision 1).* One method that returns the monitor in use needs no new port. But it returns an ID only, and two sources would have to agree on monitor positions. The countdown, saved areas and the unplugged-monitor check would each need a separate fix.
- *A focused flag on `Monitor`, set during a capture (decision 1).* It needs no extra call, and its answer always matches the frames. But there is no answer without a capture. The countdown, saved areas and the unplugged-monitor check would each still need their own list.

**Consequences.**
- Phase 2 changes desktop pixels on Wayland with mixed scales. A saved area can then move once. Phases 2 and 3 are released together, and the release notes ask those users to set the area again.
- Captures of one monitor are native on wlroots. KWin and the portal deliver one joined picture, so their lower-scale parts are reduced to the monitor's size. The size is right, but the pixels are resampled. Phase 2 first tries one KWin capture per output.
- Where scales differ, the pixel space has gaps. A region drawn across such monitors includes the gap, which is transparent in the saved image. A window across two such monitors takes the scale of the monitor under its centre, so part of its outline is off.
- The list and the frames can disagree when a monitor is connected between the two calls. For a capture the frames win. A monitor the list names but the frames lack is skipped, and the fallback order goes on.
- When `list` fails, a window opens where GPUI puts it, a recording goes on without the check, and a saved area that names a monitor stops with a message.
- The region session never waits for `in_use`. If there is no answer when the frames arrive, it uses the fallback order. "Capture active monitor" waits at most 500 ms for it.
- No new crate, and `deps-policy.toml` does not change.
