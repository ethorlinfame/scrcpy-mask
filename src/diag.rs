// EIS: input-pipeline diagnostic journal (toggle with F9).
//
// Records a CSV of mouse -> touch injection health so the exact mouse settings
// can be tuned from real data instead of guesswork. This does NOT look at the
// screen or analyse the image: it only measures the input pipeline timing.
//
// Signals captured per ~100 ms bucket:
//   - raw mouse movement (cadence + distance)
//   - app loop stutter (worst frame gap in the bucket)
//   - decoded video FPS and stalls (reuses DECODED_FRAMES)
//   - FPS-camera touch sends (recenter-loop multiplication)
//   - control-channel socket writes, bytes, worst write latency, and lagged
//     (dropped) events -> the desync source
//
// The file lands in <data_dir>/eis-diag/eis-diag-YYYYMMDD-HHMMSS.csv and its
// path is pushed to the UI over the websocket when the journal stops.

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use bevy::ecs::resource::Resource;
use bevy::ecs::system::{Res, ResMut};
use bevy::input::mouse::AccumulatedMouseMotion;
use bevy::input::{ButtonInput, keyboard::KeyCode};
use bevy::state::state::State;

use crate::config::LocalConfig;
use crate::mask::mapping::cursor::{ActiveCursorFpsConfig, CursorState, FPS_TOUCH_SENDS};
use crate::scrcpy::connection::{
    CONTROL_BYTES, CONTROL_LAGGED, CONTROL_WRITES, CONTROL_WRITE_MAX_US, DECODED_FRAMES,
};
use crate::utils::{ChannelSenderWS, relate_to_data_path};
use crate::web::ws::WebSocketNotification;

/// Flush a CSV row roughly every this many milliseconds.
const BUCKET_MS: u128 = 100;

/// Snapshot of the pipeline atomics, taken at each bucket boundary.
#[derive(Clone, Copy, Default)]
struct Counters {
    touch_sends: u64,
    ctrl_writes: u64,
    ctrl_bytes: u64,
    ctrl_lagged: u64,
    decoded: u64,
}

impl Counters {
    fn sample() -> Self {
        Self {
            touch_sends: FPS_TOUCH_SENDS.load(Ordering::Relaxed),
            ctrl_writes: CONTROL_WRITES.load(Ordering::Relaxed),
            ctrl_bytes: CONTROL_BYTES.load(Ordering::Relaxed),
            ctrl_lagged: CONTROL_LAGGED.load(Ordering::Relaxed),
            decoded: DECODED_FRAMES.load(Ordering::Relaxed),
        }
    }
}

#[derive(Resource)]
pub struct DiagLog {
    active: bool,
    writer: Option<BufWriter<File>>,
    path: Option<PathBuf>,
    /// Start of the whole journal (for the absolute t_ms column).
    start: Instant,
    /// Start of the current bucket.
    bucket_start: Instant,
    /// End of the previous frame, for worst frame-gap detection.
    last_frame: Instant,
    /// Atomics snapshot at the start of the current bucket.
    base: Counters,
    /// Accumulators for the current bucket.
    frames: u32,
    mouse_frames: u32,
    mouse_dist: f32,
    max_frame_dt_ms: f32,
    /// Whether the previous bucket saw decoded frames (for stall detection).
    was_streaming: bool,
}

impl Default for DiagLog {
    fn default() -> Self {
        let now = Instant::now();
        Self {
            active: false,
            writer: None,
            path: None,
            start: now,
            bucket_start: now,
            last_frame: now,
            base: Counters::default(),
            frames: 0,
            mouse_frames: 0,
            mouse_dist: 0.0,
            max_frame_dt_ms: 0.0,
            was_streaming: false,
        }
    }
}

impl DiagLog {
    fn reset_bucket(&mut self, now: Instant) {
        self.bucket_start = now;
        self.base = Counters::sample();
        // Reset the per-bucket worst write latency so each row is independent.
        CONTROL_WRITE_MAX_US.store(0, Ordering::Relaxed);
        self.frames = 0;
        self.mouse_frames = 0;
        self.mouse_dist = 0.0;
        self.max_frame_dt_ms = 0.0;
    }
}

/// Current Unix time in seconds (0 if the clock is before the epoch).
fn unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Build the journal file path: <data_dir>/eis-diag/eis-diag-<unix_secs>.csv
fn new_log_path() -> PathBuf {
    let name = format!("eis-diag-{}.csv", unix_secs());
    relate_to_data_path(["eis-diag", &name])
}

fn open_log() -> Option<(BufWriter<File>, PathBuf)> {
    let path = new_log_path();
    if let Some(parent) = path.parent() {
        if let Err(e) = fs::create_dir_all(parent) {
            log::warn!("[EIS] diag: cannot create log dir: {}", e);
            return None;
        }
    }
    match File::create(&path) {
        Ok(file) => Some((BufWriter::new(file), path)),
        Err(e) => {
            log::warn!("[EIS] diag: cannot create log file: {}", e);
            None
        }
    }
}

/// F9 toggles the journal on/off.
pub fn handle_diag_toggle(
    keys: Res<ButtonInput<KeyCode>>,
    fps_config: Res<ActiveCursorFpsConfig>,
    ws: Res<ChannelSenderWS>,
    mut diag: ResMut<DiagLog>,
) {
    if !keys.just_pressed(KeyCode::F9) {
        return;
    }

    if diag.active {
        // Stop: flush the final bucket header-less, close, and notify the UI.
        if let Some(mut writer) = diag.writer.take() {
            let _ = writer.flush();
        }
        diag.active = false;
        let path = diag
            .path
            .take()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_default();
        log::info!("[EIS] F9: diagnostic journal OFF -> {}", path);
        let _ = ws.0.send(WebSocketNotification::DiagLog {
            active: false,
            path: Some(path),
        });
        return;
    }

    // Start.
    let Some((mut writer, path)) = open_log() else {
        return;
    };

    let cfg = LocalConfig::get();
    let sens = fps_config.sensitivity;
    // Header: context + column names. Lines starting with '#' are metadata.
    let _ = writeln!(
        writer,
        "# EIS diagnostic journal\n\
         # started_unix={}\n\
         # sensitivity_x={:.3} sensitivity_y={:.3}\n\
         # video_bit_rate={} video_max_fps={} video_max_size={}\n\
         # touch_backend={:?}\n\
         t_ms,dur_ms,sens_x,sens_y,fps_mode,frames,mouse_frames,mouse_dist_px,\
         max_frame_dt_ms,video_fps,stall,touch_sends,ctrl_writes,ctrl_bytes,\
         ctrl_lagged,ctrl_write_max_us",
        unix_secs(),
        sens.x,
        sens.y,
        cfg.video_bit_rate,
        cfg.video_max_fps,
        cfg.video_max_size,
        cfg.touch_backend,
    );
    let _ = writer.flush();

    let now = Instant::now();
    diag.active = true;
    diag.writer = Some(writer);
    diag.path = Some(path.clone());
    diag.start = now;
    diag.last_frame = now;
    diag.was_streaming = false;
    diag.reset_bucket(now);

    log::info!("[EIS] F9: diagnostic journal ON -> {:?}", path);
    let _ = ws.0.send(WebSocketNotification::DiagLog {
        active: true,
        path: Some(path.to_string_lossy().to_string()),
    });
}

/// Per-frame sampler: accumulates into the current bucket and flushes a CSV row
/// every BUCKET_MS. Cheap and non-blocking; a no-op while the journal is off.
pub fn handle_diag_sample(
    motion: Res<AccumulatedMouseMotion>,
    cursor_state: Res<State<CursorState>>,
    fps_config: Res<ActiveCursorFpsConfig>,
    mut diag: ResMut<DiagLog>,
) {
    if !diag.active {
        return;
    }

    let now = Instant::now();

    // Frame gap (app loop stutter): spikes here mean the mask itself is late to
    // process the mouse, which feels like input lag regardless of the network.
    let frame_dt_ms = now.duration_since(diag.last_frame).as_secs_f32() * 1000.0;
    diag.last_frame = now;
    diag.frames += 1;
    if frame_dt_ms > diag.max_frame_dt_ms {
        diag.max_frame_dt_ms = frame_dt_ms;
    }

    let delta = motion.delta;
    if delta != bevy::math::Vec2::ZERO {
        diag.mouse_frames += 1;
        diag.mouse_dist += delta.length();
    }

    let elapsed = now.duration_since(diag.bucket_start).as_millis();
    if elapsed < BUCKET_MS {
        return;
    }

    // Close the bucket: compute deltas since the bucket base snapshot.
    let cur = Counters::sample();
    let dur_ms = elapsed as f32;
    let dur_s = (dur_ms / 1000.0).max(0.001);

    let decoded_delta = cur.decoded.wrapping_sub(diag.base.decoded);
    let video_fps = (decoded_delta as f32 / dur_s).round() as u32;
    // Stall: we were streaming in a previous bucket but produced no frame now.
    let stall = if decoded_delta == 0 && diag.was_streaming {
        1
    } else {
        0
    };
    if decoded_delta > 0 {
        diag.was_streaming = true;
    }

    let touch_sends = cur.touch_sends.wrapping_sub(diag.base.touch_sends);
    let ctrl_writes = cur.ctrl_writes.wrapping_sub(diag.base.ctrl_writes);
    let ctrl_bytes = cur.ctrl_bytes.wrapping_sub(diag.base.ctrl_bytes);
    let ctrl_lagged = cur.ctrl_lagged.wrapping_sub(diag.base.ctrl_lagged);
    let ctrl_write_max_us = CONTROL_WRITE_MAX_US.load(Ordering::Relaxed);

    let t_ms = now.duration_since(diag.start).as_millis();
    let fps_mode = if *cursor_state.get() == CursorState::Fps {
        1
    } else {
        0
    };
    let sens = fps_config.sensitivity;

    // Copy the bucket accumulators into locals so the writer borrow below does
    // not conflict with reading the DiagLog fields.
    let frames = diag.frames;
    let mouse_frames = diag.mouse_frames;
    let mouse_dist = diag.mouse_dist;
    let max_frame_dt_ms = diag.max_frame_dt_ms;

    // Only write rows with activity (mouse moved or an anomaly), to keep the
    // file small during idle periods.
    let interesting = mouse_frames > 0 || stall == 1 || ctrl_lagged > 0;
    if interesting {
        if let Some(writer) = diag.writer.as_mut() {
            let _ = writeln!(
                writer,
                "{},{:.0},{:.3},{:.3},{},{},{},{:.0},{:.1},{},{},{},{},{},{},{}",
                t_ms,
                dur_ms,
                sens.x,
                sens.y,
                fps_mode,
                frames,
                mouse_frames,
                mouse_dist,
                max_frame_dt_ms,
                video_fps,
                stall,
                touch_sends,
                ctrl_writes,
                ctrl_bytes,
                ctrl_lagged,
                ctrl_write_max_us,
            );
            let _ = writer.flush();
        }
    }

    diag.reset_bucket(now);
}
