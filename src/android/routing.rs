// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! Routing facts of the device for the dump: what an app can read about how
//! Android routes audio, so that a dump shows the direct outputs of a device
//! and the switches of its vendor. Only the facts found are written; a probe
//! that fails writes its error once.

use std::fmt::Write;

use crate::android::output::direct;
use crate::android::platform::Platform;
use crate::android::policy::AudioPolicy;

/// Words that mark a system property as audio routing.
const PROPERTY_WORDS: [&str; 4] = ["audio", "offload", "hifi", "dac"];
/// Words that mark a vendor addition to the audio framework or a setting
/// of the built-in DAC.
const VENDOR_WORDS: [&str; 4] = ["hifi", "dac", "quad", "lge"];
/// Longest text of one dump line of a file line.
const LINE_CHARS: usize = 400;

/// Writes every routing fact the app can read to `out`, a line each.
pub(crate) fn write(out: &mut String, platform: &dyn Platform, policy: &AudioPolicy) {
    write_policy(out, policy);
    write_properties(out, platform);
    match platform.audio_routes() {
        Ok(Some(routes)) => direct::write_routes(out, "audio routes", &routes),
        Ok(None) => {}
        Err(error) => {
            let _ = writeln!(out, "audio routes not read: {error}");
        }
    }
    write_framework(out, platform);
    write_settings(out, platform);
}

fn write_policy(out: &mut String, policy: &AudioPolicy) {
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
                    let _ = writeln!(out, "policy {}:{}: {piece}", file.path, number + 1);
                } else {
                    let _ = writeln!(
                        out,
                        "policy {}:{} (continued): {piece}",
                        file.path,
                        number + 1
                    );
                }
            }
        }
    }
}

fn write_properties(out: &mut String, platform: &dyn Platform) {
    let text = match platform.system_properties() {
        Ok(text) => text,
        Err(error) => {
            let _ = writeln!(out, "system properties not read: {error}");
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
            let _ = writeln!(out, "system property {key} = {value}");
        }
    }
}

fn write_framework(out: &mut String, platform: &dyn Platform) {
    let classes = match platform.framework_members() {
        Ok(Some(classes)) => classes,
        Ok(None) => return,
        Err(error) => {
            let _ = writeln!(out, "framework audio classes not read: {error}");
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
                let _ = writeln!(out, "framework {}.{name} = {value}", class.class_name);
            }
        }
        for member in class
            .members
            .iter()
            .filter(|member| contains_any(member, &VENDOR_WORDS))
        {
            let _ = writeln!(out, "framework {}.{member}", class.class_name);
        }
    }
}

fn write_settings(out: &mut String, platform: &dyn Platform) {
    match platform.settings() {
        Ok(rows) => {
            for row in rows
                .iter()
                .filter(|row| contains_any(&row.name, &VENDOR_WORDS))
            {
                let _ = writeln!(out, "setting {}.{} = {}", row.table, row.name, row.value);
            }
        }
        Err(error) => {
            let _ = writeln!(out, "settings not read: {error}");
        }
    }
}

fn contains_any(text: &str, words: &[&str]) -> bool {
    let text = text.to_ascii_lowercase();
    words.iter().any(|word| text.contains(word))
}
