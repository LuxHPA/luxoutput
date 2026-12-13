//! Routing facts of the device for the diagnostic log: what an app can read
//! about how Android routes audio, so that a log shows the direct outputs
//! of a device and the switches of its vendor. Only the facts found are
//! logged; a probe that fails logs its error once.

use crate::android::output::direct;
use crate::android::platform::Platform;
use crate::android::policy::AudioPolicy;

/// Words that mark a system property as audio routing.
const PROPERTY_WORDS: [&str; 4] = ["audio", "offload", "hifi", "dac"];
/// Words that mark a vendor addition to the audio framework or a setting
/// of the built-in DAC.
const VENDOR_WORDS: [&str; 4] = ["hifi", "dac", "quad", "lge"];
/// Longest text of one log record of a file line.
const LINE_CHARS: usize = 400;

/// Logs every routing fact the app can read.
pub(crate) fn log(platform: &dyn Platform, policy: &AudioPolicy) {
    log_policy(policy);
    log_properties(platform);
    match platform.audio_routes() {
        Ok(Some(routes)) => direct::log_routes("audio routes", &routes),
        Ok(None) => {}
        Err(error) => log::warn!("audio routes not read: {error}"),
    }
    log_framework(platform);
    log_settings(platform);
}

fn log_policy(policy: &AudioPolicy) {
    for file in &policy.files {
        let Ok(text) = &file.content else {
            continue;
        };
        // Volume curves and the other included files declare no output.
        if !text.contains("mixPort") && !text.contains("outputs") {
            continue;
        }
        for (number, line) in text.lines().enumerate() {
            let line = line.trim_end();
            if line.trim().is_empty() {
                continue;
            }
            let chars: Vec<char> = line.chars().collect();
            for (part, piece) in chars.chunks(LINE_CHARS).enumerate() {
                let piece: String = piece.iter().collect();
                if part == 0 {
                    log::info!("policy {}:{}: {piece}", file.path, number + 1);
                } else {
                    log::info!("policy {}:{} (continued): {piece}", file.path, number + 1);
                }
            }
        }
    }
}

fn log_properties(platform: &dyn Platform) {
    let text = match platform.system_properties() {
        Ok(text) => text,
        Err(error) => {
            log::warn!("system properties not read: {error}");
            return;
        }
    };
    for line in text.lines() {
        let Some((key, value)) = line.split_once("]: [") else {
            continue;
        };
        let key = key.trim_start_matches('[');
        let value = value.trim_end_matches(']');
        if contains_any(key, &PROPERTY_WORDS) {
            log::info!("system property {key} = {value}");
        }
    }
}

fn log_framework(platform: &dyn Platform) {
    let classes = match platform.framework_members() {
        Ok(Some(classes)) => classes,
        Ok(None) => return,
        Err(error) => {
            log::warn!("framework audio classes not read: {error}");
            return;
        }
    };
    for class in &classes {
        let short = class.class_name.rsplit('.').next().unwrap_or_default();
        for (name, value) in &class.constants {
            let listed = (short == "AudioAttributes" && name.starts_with("FLAG_"))
                || (short == "AudioFormat" && name.starts_with("ENCODING_"))
                || contains_any(name, &VENDOR_WORDS);
            if listed {
                log::info!("framework {}.{name} = {value}", class.class_name);
            }
        }
        for member in class
            .members
            .iter()
            .filter(|member| contains_any(member, &VENDOR_WORDS))
        {
            log::info!("framework {}.{member}", class.class_name);
        }
    }
}

fn log_settings(platform: &dyn Platform) {
    match platform.settings() {
        Ok(rows) => {
            for row in rows
                .iter()
                .filter(|row| contains_any(&row.name, &VENDOR_WORDS))
            {
                log::info!("setting {}.{} = {}", row.table, row.name, row.value);
            }
        }
        Err(error) => log::warn!("settings not read: {error}"),
    }
}

fn contains_any(text: &str, words: &[&str]) -> bool {
    let text = text.to_ascii_lowercase();
    words.iter().any(|word| text.contains(word))
}
