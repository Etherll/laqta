# ADR 034: The recorder proves an encoder, the Recording session chooses it

Status: accepted (2026-11-30)

**Context.**
- A hardware encoder in an FFmpeg build says nothing about the machine: the driver, the GPU, the frame size and the options decide whether it records. VA-API was tied to the first render node, which on a PC with two GPUs can be the one that cannot encode.
- The same CRF number gives a different picture in each codec, so one number was no quality setting.
- People share recordings through services with a size limit.

**Decision.**
1. **`RecordingSettings::codec` stays the concrete encoder.** Its format and its hardware family are read from it (`VideoCodec::format`, `vendor`, `with`). Automatic choice is a flag beside it, so older settings files load unchanged.
2. **`Media::pick_encoder(candidates, spec)`** answers the first candidate that really encodes `spec` here, or `Unsupported` (ADR 018). The FFmpeg adapter runs each one for a fraction of a second with the recording's own arguments and size, and remembers the answer for a minute: a GPU that worked can be busy later. No size or vendor limits are written down, so it holds on every OS, driver and FFmpeg build. It never downloads FFmpeg or asks for it.
3. **The Recording session chooses.** `VideoCodec::encoder_candidates` lists what to try. On `Unsupported` the session records with the format's software encoder, and emits a `StepFailed` warning when the encoder was the user's own choice. The settings page shows the same answers as labels only.
4. **Quality levels** (`Quality::Level`) are domain values; `laqta-media` holds each encoder's number for them.
5. **Fit to a size is a step of the Recording session** after stop: `fit_plan` (pure) turns the target into bitrates and a height, `Media::transcode` carries it out with the software encoder, and the result replaces the recording only when it fits. It works the same after FFmpeg and after the native recorder.

**Rejected.**
- **Splitting the stored codec into format and hardware:** it needs a migration and older versions could not read the file.
- **A list of working encoders that callers check:** that is the capability flag of ADR 018.
- **Fitting inside the FFmpeg recorder:** the native recorder would not have it.
- **Encoding to the target while recording:** the length is not known until stop.

**Consequences.**
- A recording with a hardware encoder may start later, before the countdown: usually well under a second for each encoder tried, and at most ten.
- A fit needs FFmpeg, so a native recording with a target size asks for it before it starts.
- FFmpeg is downloaded before the check (`Media::prepare`, ADR 005), so a first recording is checked like any other.
- The native Windows recorder has an encoder of its own: what it records is not checked. If it cannot start, FFmpeg takes over with an encoder checked then, and a fallback to software is only logged.
- A fit cannot be cancelled. Quitting waits for it; quitting a second time does not, and leaves the recording as it was.
- A fit keeps the format, and drops sharp text and the keyframe interval.
- The native Windows recorder declines the new options (ADR 005), and FFmpeg records.
