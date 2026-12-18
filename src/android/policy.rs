// SPDX-FileCopyrightText: 2026 Simone Filippini <info@simonefilippini.it>
// SPDX-License-Identifier: GPL-3.0-or-later

//! The audio policy configuration of the device, read from the files an
//! app can read. It declares the output streams (mix ports) of the audio
//! HAL with their flags, so it tells which direct outputs the device can
//! open. Android does not expose it through any API.

use std::collections::VecDeque;
use std::io;

use crate::android::output::Section;

/// Where Android and the vendors keep the policy configuration, XML first.
const PATHS: [&str; 18] = [
    "/vendor/etc/audio_policy_configuration.xml",
    "/system/etc/audio_policy_configuration.xml",
    "/odm/etc/audio_policy_configuration.xml",
    "/system/vendor/etc/audio_policy_configuration.xml",
    "/system/vendor/audio_policy_configuration.xml",
    "/vendor/etc/audio/audio_policy_configuration.xml",
    "/vendor/etc/audio/sku_parrot/audio_policy_configuration.xml",
    "/vendor/etc/audio/primary_audio_policy_configuration.xml",
    "/system/vendor/etc/primary_audio_policy_configuration.xml",
    "/vendor/etc/audio_policy.conf",
    "/system/etc/audio_policy.conf",
    "/system/vendor/etc/audio_policy.conf",
    "/system/vendor/audio_policy.conf",
    "/vendor/etc/audio_output_policy.conf",
    "/system/etc/audio_output_policy.conf",
    "/system/vendor/etc/audio_output_policy.conf",
    "/system/vendor/audio_output_policy.conf",
    "/system/vendor/etc/audio_io_policy.conf",
];

/// The names of the direct mix port of the built-in DAC, in order of
/// preference.
const BUILT_IN_DAC_PORTS: [&str; 5] = [
    "direct",
    "hifi",
    "direct_pcm",
    "hifi_direct",
    "high_res_audio",
];

/// PCM formats of a mix port, in order of preference for the built-in DAC,
/// with their `audio_format_t`.
const PCM_FORMATS: [(&str, u32); 5] = [
    ("AUDIO_FORMAT_PCM_24_BIT_PACKED", 0x6),
    ("AUDIO_FORMAT_PCM_8_24_BIT", 0x4),
    ("AUDIO_FORMAT_PCM_32_BIT", 0x3),
    ("AUDIO_FORMAT_PCM_FLOAT", 0x5),
    ("AUDIO_FORMAT_PCM_16_BIT", 0x1),
];

/// Maximum number of files read, includes counted.
const MAX_FILES: usize = 16;

/// A policy file that exists, with its content or why it cannot be read.
pub(crate) struct PolicyFile {
    pub(crate) path: String,
    pub(crate) content: Result<String, String>,
}

/// An output stream declared by the policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MixPort {
    file: String,
    pub(crate) name: String,
    flags: Vec<String>,
    /// The formats of its profiles.
    formats: Vec<String>,
}

/// The direct mix port of the built-in DAC, as the track asks for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirectPort {
    /// `audio_output_flags_t` of the port.
    pub(crate) flags: u32,
    /// The preferred PCM `audio_format_t` of the port, 0 for none.
    pub(crate) format: u32,
}

impl MixPort {
    fn has(&self, flag: &str) -> bool {
        self.flags.iter().any(|candidate| candidate == flag)
    }

    /// A direct output that takes PCM: direct, and neither offload, VoIP nor
    /// in-call music.
    fn is_direct_pcm(&self) -> bool {
        self.has("AUDIO_OUTPUT_FLAG_DIRECT")
            && !self.has("AUDIO_OUTPUT_FLAG_COMPRESS_OFFLOAD")
            && !self.has("AUDIO_OUTPUT_FLAG_VOIP_RX")
            && !self.has("AUDIO_OUTPUT_FLAG_INCALL_MUSIC")
    }

    fn is_hw_av_sync(&self) -> bool {
        self.has("AUDIO_OUTPUT_FLAG_HW_AV_SYNC")
    }
}

pub(crate) struct AudioPolicy {
    pub(crate) files: Vec<PolicyFile>,
    pub(crate) outputs: Vec<MixPort>,
}

impl AudioPolicy {
    /// Reads the known files and the XML files they include, keeping the
    /// ones that exist.
    pub(crate) fn read() -> Self {
        let mut pending: VecDeque<String> = PATHS.iter().map(|path| (*path).to_owned()).collect();
        let mut files: Vec<PolicyFile> = Vec::new();
        while let Some(path) = pending.pop_front() {
            if files.len() >= MAX_FILES || files.iter().any(|file| file.path == path) {
                continue;
            }
            let content = match std::fs::read(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                content => content
                    .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
                    .map_err(|error| error.to_string()),
            };
            if let Ok(text) = &content
                && path.ends_with(".xml")
            {
                let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
                for include in includes(text) {
                    pending.push_back(if include.starts_with('/') {
                        include
                    } else {
                        format!("{directory}/{include}")
                    });
                }
            }
            files.push(PolicyFile { path, content });
        }
        let outputs = files
            .iter()
            .filter_map(|file| {
                let text = file.content.as_ref().ok()?;
                Some(if file.path.ends_with(".xml") {
                    xml_outputs(&file.path, text)
                } else {
                    conf_outputs(&file.path, text)
                })
            })
            .flatten()
            .collect();
        Self { files, outputs }
    }

    /// Whether at least one policy file could be read.
    pub(crate) fn readable(&self) -> bool {
        self.files.iter().any(|file| file.content.is_ok())
    }

    /// The first mix port named for the direct output of the built-in DAC,
    /// with its flags and its preferred PCM format; without a PCM format,
    /// no flags.
    pub(crate) fn built_in_dac_port(&self) -> Option<DirectPort> {
        let port = BUILT_IN_DAC_PORTS
            .iter()
            .find_map(|name| self.outputs.iter().find(|output| output.name == *name))?;
        let format = PCM_FORMATS
            .iter()
            .find(|(name, _)| port.formats.iter().any(|format| format == name))
            .map_or(0, |(_, format)| *format);
        let flags = if format == 0 {
            0
        } else {
            crate::android::names::OUTPUT_FLAGS
                .iter()
                .filter(|(_, name)| port.has(&format!("AUDIO_OUTPUT_FLAG_{name}")))
                .fold(0, |flags, (bit, _)| flags | *bit as u32)
        };
        Some(DirectPort { flags, format })
    }

    pub(crate) fn declares_hw_av_sync(&self) -> bool {
        self.outputs.iter().any(MixPort::is_hw_av_sync)
    }

    /// The direct PCM outputs the policy declares, by name.
    pub(crate) fn direct_outputs(&self) -> Option<String> {
        let names: Vec<&str> = self
            .outputs
            .iter()
            .filter(|output| output.is_direct_pcm())
            .map(|output| output.name.as_str())
            .collect();
        (!names.is_empty()).then(|| names.join(", "))
    }

    pub(crate) fn section(&self) -> Section {
        let mut section = Section::new("Audio policy");
        for file in &self.files {
            section.item(
                file.path.clone(),
                match &file.content {
                    Ok(text) => format!("read, {} bytes", text.len()),
                    Err(error) => format!("not readable: {error}"),
                },
            );
        }
        if !self.readable() {
            section.item("Policy files", "none readable");
            return section;
        }
        for output in &self.outputs {
            let kind = if output.is_direct_pcm() {
                "direct PCM output"
            } else {
                "output"
            };
            section.item(
                format!("{kind} {}", output.name),
                format!(
                    "{}; formats {} ({})",
                    output.flags.join("|"),
                    if output.formats.is_empty() {
                        "not declared".to_owned()
                    } else {
                        output.formats.join("|")
                    },
                    output.file
                ),
            );
        }
        section.item(
            "HW A/V sync output",
            if self.declares_hw_av_sync() {
                "declared"
            } else {
                "not declared"
            },
        );
        section
    }
}

/// The `href` of every `xi:include` of an XML file.
fn includes(text: &str) -> Vec<String> {
    tags(text, "xi:include")
        .into_iter()
        .filter_map(|tag| attribute(tag, "href"))
        .collect()
}

/// The source mix ports of an XML policy, with the formats of the profiles
/// they enclose.
fn xml_outputs(path: &str, text: &str) -> Vec<MixPort> {
    tags(text, "mixPort")
        .into_iter()
        .filter(|tag| attribute(tag, "role").as_deref() == Some("source"))
        .map(|tag| {
            let start = tag.as_ptr() as usize - text.as_ptr() as usize + tag.len();
            let body = if tag.ends_with('/') {
                ""
            } else {
                let rest = &text[start..];
                &rest[..rest.find("</mixPort>").unwrap_or(rest.len())]
            };
            MixPort {
                file: path.to_owned(),
                name: attribute(tag, "name").unwrap_or_default(),
                flags: attribute(tag, "flags")
                    .map(|flags| split_flags(&flags))
                    .unwrap_or_default(),
                formats: tags(body, "profile")
                    .into_iter()
                    .filter_map(|profile| attribute(profile, "format"))
                    .flat_map(|formats| split_flags(&formats))
                    .collect(),
            }
        })
        .collect()
}

/// The start tags named `name`, without the brackets.
fn tags<'a>(text: &'a str, name: &str) -> Vec<&'a str> {
    let open = format!("<{name}");
    text.match_indices(open.as_str())
        .filter_map(|(start, _)| {
            let rest = &text[start + open.len()..];
            rest.starts_with(|c: char| c.is_whitespace() || c == '/' || c == '>')
                .then(|| rest.find('>').map(|end| &rest[..end]))
                .flatten()
        })
        .collect()
}

fn attribute(tag: &str, name: &str) -> Option<String> {
    let mut rest = tag;
    loop {
        let index = rest.find(name)?;
        let before = rest[..index].chars().next_back();
        let after = rest[index + name.len()..].trim_start();
        rest = &rest[index + name.len()..];
        if before.is_some_and(|c| !c.is_whitespace()) {
            continue;
        }
        let Some(value) = after.strip_prefix('=') else {
            continue;
        };
        let value = value.trim_start();
        let quote = value.chars().next()?;
        if quote != '"' && quote != '\'' {
            return None;
        }
        let value = &value[1..];
        return value.find(quote).map(|end| value[..end].to_owned());
    }
}

fn split_flags(flags: &str) -> Vec<String> {
    flags
        .split(['|', ' ', ','])
        .map(str::trim)
        .filter(|flag| !flag.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The output sections of a legacy `.conf` policy: every section with a
/// `flags` entry nested in an `outputs` section, with its `formats`.
fn conf_outputs(path: &str, text: &str) -> Vec<MixPort> {
    let mut outputs = Vec::new();
    let mut stack: Vec<MixPort> = Vec::new();
    let mut previous: Option<&str> = None;
    let mut tokens = text
        .lines()
        .map(|line| line.split('#').next().unwrap_or_default())
        .flat_map(str::split_whitespace)
        .peekable();
    while let Some(token) = tokens.next() {
        match token {
            "{" => stack.push(MixPort {
                file: path.to_owned(),
                name: previous.unwrap_or_default().to_owned(),
                flags: Vec::new(),
                formats: Vec::new(),
            }),
            "}" => {
                if let Some(section) = stack.pop()
                    && !section.flags.is_empty()
                    && stack.iter().any(|outer| outer.name == "outputs")
                {
                    outputs.push(section);
                }
            }
            "flags" | "formats" => {
                if let (Some(section), Some(values)) = (stack.last_mut(), tokens.peek()) {
                    let values = split_flags(values);
                    if token == "flags" {
                        section.flags = values;
                    } else {
                        section.formats = values;
                    }
                }
            }
            _ => {}
        }
        previous = Some(token);
    }
    outputs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_mix_ports_of_both_formats() {
        let xml = r#"<mixPorts>
            <mixPort name="primary output" role="source" flags="AUDIO_OUTPUT_FLAG_FAST|AUDIO_OUTPUT_FLAG_PRIMARY">
            </mixPort>
            <mixPort name="direct_pcm" role="source"
                    flags="AUDIO_OUTPUT_FLAG_DIRECT">
                <profile name="" format="AUDIO_FORMAT_PCM_16_BIT" samplingRates="44100"/>
                <profile name="" format="AUDIO_FORMAT_PCM_24_BIT_PACKED,AUDIO_FORMAT_PCM_8_24_BIT"/>
            </mixPort>
            <mixPort name="primary input" role="sink">
            </mixPorts><xi:include href="usb_audio_policy_configuration.xml"/>"#;
        let outputs = xml_outputs("a.xml", xml);
        assert_eq!(outputs.len(), 2);
        assert!(outputs[0].formats.is_empty());
        assert!(outputs[1].is_direct_pcm());
        assert_eq!(outputs[1].formats.len(), 3);
        assert_eq!(includes(xml), ["usb_audio_policy_configuration.xml"]);
        let conf = "outputs {\n  direct_pcm {\n    flags AUDIO_OUTPUT_FLAG_DIRECT|AUDIO_OUTPUT_FLAG_DIRECT_PCM # pcm\n    formats AUDIO_FORMAT_PCM_16_BIT|AUDIO_FORMAT_PCM_32_BIT\n  }\n  hw {\n    flags AUDIO_OUTPUT_FLAG_DIRECT|AUDIO_OUTPUT_FLAG_HW_AV_SYNC\n  }\n}\n";
        let outputs = conf_outputs("b.conf", conf);
        assert_eq!(outputs[0].name, "direct_pcm");
        assert!(outputs[1].is_hw_av_sync());
        let policy = AudioPolicy {
            files: Vec::new(),
            outputs,
        };
        assert_eq!(
            policy.built_in_dac_port(),
            Some(DirectPort {
                flags: 0x2001,
                format: 0x3
            })
        );
    }
}
