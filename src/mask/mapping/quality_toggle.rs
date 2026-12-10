// EIS: F10 "overheating" quality toggle.
// Press F10 to drop the video quality (lower bitrate/fps/size) when the phone
// heats up, then F10 again to restore the normal quality once it cools down.
// scrcpy can't change encoder quality live, so each toggle triggers a quick
// reconnect (~1-2 s blip) that re-reads the (updated) config.

use bevy::ecs::{
    resource::Resource,
    system::{Res, ResMut},
};
use bevy::input::{ButtonInput, keyboard::KeyCode};

use crate::config::LocalConfig;
use crate::tokio_tasks::TokioTasksRuntime;
use crate::utils::share::ControlledDevice;

/// Lowered "cool" targets, only ever applied as an upper bound on the user's
/// current values (never raise anything).
const COOL_MAX_FPS: u32 = 30;
const COOL_BIT_RATE: u32 = 6_000_000; // 6 Mbps
const COOL_MAX_SIZE: u32 = 1280;

#[derive(Resource, Default)]
pub struct CoolMode {
    active: bool,
    /// Saved (bit_rate, max_size, max_fps) to restore when leaving cool mode.
    saved: Option<(u32, u32, u32)>,
}

pub fn handle_quality_toggle(
    keys: Res<ButtonInput<KeyCode>>,
    mut cool: ResMut<CoolMode>,
    runtime: ResMut<TokioTasksRuntime>,
) {
    if !keys.just_pressed(KeyCode::F10) {
        return;
    }

    // Need a connected main device to reconnect.
    let device = match ControlledDevice::get_main_device_blocking() {
        Some(d) => d,
        None => return,
    };

    if !cool.active {
        // Enter cool mode: remember current, then lower (bounded).
        let cfg = LocalConfig::get();
        let normal = (cfg.video_bit_rate, cfg.video_max_size, cfg.video_max_fps);
        cool.saved = Some(normal);
        // Persist the normal quality first: if the app is closed while cool
        // mode is on, it is restored at the next launch (see main.rs).
        LocalConfig::set_cool_saved(Some(normal));

        LocalConfig::set_video_bit_rate(cfg.video_bit_rate.min(COOL_BIT_RATE));
        LocalConfig::set_video_max_fps(if cfg.video_max_fps == 0 {
            COOL_MAX_FPS
        } else {
            cfg.video_max_fps.min(COOL_MAX_FPS)
        });
        LocalConfig::set_video_max_size(if cfg.video_max_size == 0 {
            COOL_MAX_SIZE
        } else {
            cfg.video_max_size.min(COOL_MAX_SIZE)
        });
        cool.active = true;
        log::info!("[EIS] F10: cool mode ON (lowered quality)");
    } else {
        // Restore the saved normal quality.
        let saved = LocalConfig::get().cool_saved.or(cool.saved.take());
        cool.saved = None;
        if let Some((bit_rate, max_size, max_fps)) = saved {
            LocalConfig::set_video_bit_rate(bit_rate);
            LocalConfig::set_video_max_size(max_size);
            LocalConfig::set_video_max_fps(max_fps);
        }
        LocalConfig::set_cool_saved(None);
        cool.active = false;
        log::info!("[EIS] F10: cool mode OFF (restored quality)");
    }

    // Trigger a reconnect through our own local web API; it re-reads the config
    // we just updated and re-establishes the stream at the new quality.
    let web_port = LocalConfig::get().web_port;
    let device_id = device.device_id.clone();
    runtime.spawn_background_task(move |_ctx| async move {
        let url = format!("http://127.0.0.1:{}/api/device/reconnect_device", web_port);
        let body = serde_json::json!({
            "device_id": device_id,
            "video": true,
            "audio": false,
        });
        let client = reqwest::Client::new();
        if let Err(e) = client.post(&url).json(&body).send().await {
            log::warn!("[EIS] F10 reconnect request failed: {}", e);
        }
    });
}
