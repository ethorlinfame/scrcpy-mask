// EIS: virtual UHID keyboard, mirrors uhid_touch.rs.
// A standard HID boot keyboard (8-byte report: 1 modifier byte, 1 reserved,
// 6 key slots). Presented to Android as a real USB keyboard so the phone
// decodes it with ITS OWN layout (set the phone to French to type AZERTY),
// which fixes the QWERTY-vs-AZERTY mismatch of SDK key injection and lets
// the user chat in-game.

pub const DEVICE_ID: u16 = 0x454b; // "EK" — distinct from touch (0x544d)
pub const DEVICE_NAME: &str = "EIS keyboard";
pub const REPORT_LEN: usize = 8; // [modifiers, reserved, k0..k5]
const MAX_KEYS: usize = 6;

/// Standard HID boot-keyboard report descriptor.
pub fn descriptor() -> Vec<u8> {
    vec![
        0x05, 0x01, // Usage Page (Generic Desktop)
        0x09, 0x06, // Usage (Keyboard)
        0xa1, 0x01, // Collection (Application)
        0x05, 0x07, //   Usage Page (Keyboard/Keypad)
        0x19, 0xe0, //   Usage Minimum (Left Control)
        0x29, 0xe7, //   Usage Maximum (Right GUI)
        0x15, 0x00, //   Logical Minimum (0)
        0x25, 0x01, //   Logical Maximum (1)
        0x75, 0x01, //   Report Size (1)
        0x95, 0x08, //   Report Count (8)
        0x81, 0x02, //   Input (Data, Var, Abs) — modifier byte
        0x95, 0x01, //   Report Count (1)
        0x75, 0x08, //   Report Size (8)
        0x81, 0x01, //   Input (Const) — reserved byte
        0x95, 0x06, //   Report Count (6)
        0x75, 0x08, //   Report Size (8)
        0x15, 0x00, //   Logical Minimum (0)
        0x25, 0x65, //   Logical Maximum (101)
        0x05, 0x07, //   Usage Page (Keyboard/Keypad)
        0x19, 0x00, //   Usage Minimum (0)
        0x29, 0x65, //   Usage Maximum (101)
        0x81, 0x00, //   Input (Data, Array) — 6 key slots
        0xc0, // End Collection
    ]
}

/// scrcpy UHID_CREATE message (same wire format as uhid_touch::create_message).
pub fn create_message() -> Vec<u8> {
    let desc = descriptor();
    let mut data = vec![12]; // scrcpy UHID_CREATE
    data.extend_from_slice(&DEVICE_ID.to_be_bytes());
    data.extend_from_slice(&[0, 0, 0, 0]); // no impersonated vendor/product
    data.push(DEVICE_NAME.len() as u8);
    data.extend_from_slice(DEVICE_NAME.as_bytes());
    data.extend_from_slice(&(desc.len() as u16).to_be_bytes());
    data.extend_from_slice(&desc);
    data
}

/// scrcpy UHID_INPUT message carrying one 8-byte keyboard report.
pub fn input_message(report: &[u8; REPORT_LEN]) -> Vec<u8> {
    let mut data = vec![13]; // UHID_INPUT
    data.extend_from_slice(&DEVICE_ID.to_be_bytes());
    data.extend_from_slice(&(REPORT_LEN as u16).to_be_bytes());
    data.extend_from_slice(report);
    data
}

/// scrcpy UHID_DESTROY message.
pub fn destroy_message() -> Vec<u8> {
    let mut data = vec![14]; // UHID_DESTROY
    data.extend_from_slice(&DEVICE_ID.to_be_bytes());
    data
}

/// Tracks currently-held keys and builds HID reports.
/// `modifiers` is the HID modifier bitmask; `keys` holds up to 6 held usages.
#[derive(Default)]
pub struct Keyboard {
    modifiers: u8,
    keys: Vec<u8>,
}

impl Keyboard {
    pub fn new() -> Self {
        Self {
            modifiers: 0,
            keys: Vec::with_capacity(MAX_KEYS),
        }
    }

    /// Press a key by HID usage code (0 = none). Returns the report to send.
    pub fn press(&mut self, usage: u8) -> [u8; REPORT_LEN] {
        if usage != 0 && !self.keys.contains(&usage) {
            if self.keys.len() >= MAX_KEYS {
                self.keys.remove(0); // drop oldest (rollover)
            }
            self.keys.push(usage);
        }
        self.report()
    }

    /// Release a key by HID usage code. Returns the report to send.
    pub fn release(&mut self, usage: u8) -> [u8; REPORT_LEN] {
        self.keys.retain(|&k| k != usage);
        self.report()
    }

    /// Set the modifier bitmask (Ctrl/Shift/Alt/GUI). Returns the report.
    pub fn set_modifiers(&mut self, modifiers: u8) -> [u8; REPORT_LEN] {
        self.modifiers = modifiers;
        self.report()
    }

    /// Release everything (used on disconnect/close to avoid stuck keys).
    pub fn release_all(&mut self) -> [u8; REPORT_LEN] {
        self.modifiers = 0;
        self.keys.clear();
        self.report()
    }

    fn report(&self) -> [u8; REPORT_LEN] {
        let mut r = [0u8; REPORT_LEN];
        r[0] = self.modifiers;
        // r[1] reserved
        for (i, &k) in self.keys.iter().take(MAX_KEYS).enumerate() {
            r[2 + i] = k;
        }
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn press_and_release_builds_rollover_report() {
        let mut kb = Keyboard::new();
        let r = kb.press(0x04); // 'a' usage
        assert_eq!(r[2], 0x04);
        let r = kb.release(0x04);
        assert_eq!(r[2], 0x00);
    }

    #[test]
    fn modifiers_and_release_all() {
        let mut kb = Keyboard::new();
        let r = kb.set_modifiers(0x02); // Left Shift
        assert_eq!(r[0], 0x02);
        kb.press(0x05);
        let r = kb.release_all();
        assert_eq!(r, [0u8; REPORT_LEN]);
    }

    #[test]
    fn create_message_has_uhid_create_tag() {
        assert_eq!(create_message()[0], 12);
        assert_eq!(input_message(&[0u8; REPORT_LEN])[0], 13);
        assert_eq!(destroy_message()[0], 14);
    }
}
