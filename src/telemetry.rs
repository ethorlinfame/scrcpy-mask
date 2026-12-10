// EIS: device telemetry for the Hub panel.
// Every 2 s, reads battery temperature/level via adb and the decoded-frame
// counter (FPS), plus the current video settings, and pushes it to the frontend
// over the existing websocket (WebSocketNotification::Telemetry).

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use bevy::ecs::system::{Res, ResMut};

use crate::config::LocalConfig;
use crate::scrcpy::adb::Device;
use crate::scrcpy::connection::DECODED_FRAMES;
use crate::tokio_tasks::TokioTasksRuntime;
use crate::utils::{ChannelSenderWS, share::ControlledDevice};
use crate::web::ws::WebSocketNotification;

/// Bevy startup system: spawn the background telemetry loop.
pub fn start_telemetry(ws: Res<ChannelSenderWS>, runtime: ResMut<TokioTasksRuntime>) {
    let ws_tx = ws.0.clone();
    runtime.spawn_background_task(move |_ctx| async move {
        let mut last_count = DECODED_FRAMES.load(Ordering::Relaxed);
        let mut last_instant = Instant::now();

        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;

            // Only report while a main device is actually connected.
            let device = match ControlledDevice::get_main_device().await {
                Some(d) => d,
                None => {
                    // reset counters so FPS isn't inflated on the next connect
                    last_count = DECODED_FRAMES.load(Ordering::Relaxed);
                    last_instant = Instant::now();
                    continue;
                }
            };

            // FPS = decoded-frame delta over the elapsed interval.
            let now_count = DECODED_FRAMES.load(Ordering::Relaxed);
            let elapsed = last_instant.elapsed().as_secs_f32().max(0.001);
            let fps = (now_count.wrapping_sub(last_count) as f32 / elapsed).round() as u32;
            last_count = now_count;
            last_instant = Instant::now();

            // Battery temp/level via adb (blocking call off the async worker).
            let device_id = device.device_id.clone();
            let (temperature, battery) =
                tokio::task::spawn_blocking(move || read_battery(&device_id))
                    .await
                    .unwrap_or((None, None));

            let cfg = LocalConfig::get();
            let _ = ws_tx.send(WebSocketNotification::Telemetry {
                temperature,
                battery,
                fps,
                bit_rate: cfg.video_bit_rate,
                max_fps: cfg.video_max_fps,
                max_size: cfg.video_max_size,
            });
        }
    });
}

/// Reads battery temperature (°C) and level (%) via `dumpsys battery`.
fn read_battery(device_id: &str) -> (Option<f32>, Option<u8>) {
    let mut out = Vec::<u8>::new();
    if Device::shell(device_id, ["dumpsys", "battery"], &mut out).is_err() {
        return (None, None);
    }
    let text = String::from_utf8_lossy(&out);
    let mut temperature = None;
    let mut battery = None;
    for line in text.lines() {
        let l = line.trim();
        if let Some(v) = l.strip_prefix("temperature:") {
            if let Ok(n) = v.trim().parse::<i32>() {
                temperature = Some(n as f32 / 10.0);
            }
        } else if let Some(v) = l.strip_prefix("level:") {
            if let Ok(n) = v.trim().parse::<u8>() {
                battery = Some(n);
            }
        }
    }
    (temperature, battery)
}
