//! Identify virtual audio cables used as the Windows call endpoints.
//!
//! VB-Cable is the default setup path. Steam Streaming devices remain a
//! fallback when they are already installed.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pair {
    VbCable,
    VbCableA,
    VbCableB,
    SteamMic,
    SteamSpeakers,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CableEnd {
    pub pair: Pair,
    /// `true` when this endpoint is the recording side of the cable.
    pub capture: bool,
}

fn normalize(name: &str) -> String {
    name.trim().to_ascii_lowercase()
}

fn strip_instance(name: &str) -> &str {
    match name.split_once(" - ") {
        Some((instance, rest)) if instance.parse::<u32>().is_ok() => rest,
        _ => name,
    }
}

fn interface_name<'a>(driver: Option<&'a str>, label: &'a str) -> &'a str {
    driver.filter(|name| !name.is_empty()).unwrap_or_else(|| {
        label
            .strip_suffix(')')
            .and_then(|s| s.rsplit_once('('))
            .map_or(label, |(_, name)| name)
    })
}

fn steam_pair(name: &str) -> Option<Pair> {
    match normalize(strip_instance(name)).as_str() {
        "steam streaming microphone" => Some(Pair::SteamMic),
        "steam streaming speakers" => Some(Pair::SteamSpeakers),
        _ => None,
    }
}

fn vb_pair(name: &str) -> Option<Pair> {
    let name = normalize(name);
    let vb = name.contains("vb-audio") || name.contains("vbaudio") || name.contains("vb audio");
    if name.contains("cable-b") || name.contains("cable b") || name.contains("vb-audio cable b") {
        return Some(Pair::VbCableB);
    }
    if name.contains("cable-a") || name.contains("cable a") || name.contains("vb-audio cable a") {
        return Some(Pair::VbCableA);
    }
    if (vb && name.contains("cable"))
        || name.starts_with("cable input")
        || name.starts_with("cable output")
    {
        return Some(Pair::VbCable);
    }
    None
}

fn vb_capture(label: &str, input: bool) -> bool {
    let label = normalize(label);
    if label.contains("cable output")
        || label.contains("cable-a output")
        || label.contains("cable-b output")
    {
        true
    } else if label.contains("cable input")
        || label.contains("cable-a input")
        || label.contains("cable-b input")
    {
        false
    } else {
        input
    }
}

/// Classify a WASAPI endpoint as one end of a supported virtual cable.
pub fn classify(driver: Option<&str>, label: &str, input: bool) -> Option<CableEnd> {
    let interface = interface_name(driver, label);
    if let Some(pair) = steam_pair(interface).or_else(|| {
        driver
            .filter(|name| !name.is_empty())
            .is_none()
            .then(|| steam_pair(label))
            .flatten()
    }) {
        return Some(CableEnd {
            pair,
            capture: input,
        });
    }
    let pair = vb_pair(interface).or_else(|| vb_pair(label))?;
    Some(CableEnd {
        pair,
        capture: vb_capture(label, input),
    })
}

pub fn pick_outgoing(ends: &[CableEnd]) -> Option<Pair> {
    [Pair::VbCable, Pair::VbCableA, Pair::SteamMic]
        .into_iter()
        .find(|pair| complete(ends, *pair))
}

pub fn pick_incoming(ends: &[CableEnd], outgoing: Option<Pair>) -> Option<Pair> {
    [Pair::SteamSpeakers, Pair::VbCableB, Pair::VbCableA]
        .into_iter()
        .find(|pair| Some(*pair) != outgoing && complete(ends, *pair))
}

fn complete(ends: &[CableEnd], pair: Pair) -> bool {
    ends.iter().any(|end| end.pair == pair && end.capture)
        && ends.iter().any(|end| end.pair == pair && !end.capture)
}

#[cfg(windows)]
pub const VB_CABLE_URL: &str = "https://vb-audio.com/Cable/";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identify_steam_cables_by_interface_or_localized_label() {
        assert_eq!(
            classify(Some("Steam Streaming Microphone"), "Entrada", true),
            Some(CableEnd {
                pair: Pair::SteamMic,
                capture: true
            })
        );
        assert_eq!(
            classify(None, "Altavoces (2 - Steam Streaming Speakers)", false),
            Some(CableEnd {
                pair: Pair::SteamSpeakers,
                capture: false
            })
        );
        assert_eq!(
            classify(None, "Steam Streaming Microphone", true).map(|end| end.pair),
            Some(Pair::SteamMic)
        );
        assert_eq!(
            classify(Some("USB Audio"), "Steam Streaming Microphone", true),
            None
        );
        assert_eq!(
            classify(None, "Other Steam Streaming Speakers", false),
            None
        );
    }

    #[test]
    fn identify_vb_cable_playback_and_recording_jacks() {
        let output = classify(
            Some("VB-Audio Virtual Cable"),
            "CABLE Input (VB-Audio Virtual Cable)",
            false,
        )
        .unwrap();
        assert_eq!(output.pair, Pair::VbCable);
        assert!(!output.capture);
        let input = classify(
            Some("VB-Audio Virtual Cable"),
            "CABLE Output (VB-Audio Virtual Cable)",
            true,
        )
        .unwrap();
        assert_eq!(input.pair, Pair::VbCable);
        assert!(input.capture);
        let cable_a = classify(None, "CABLE-A Output (VB-Audio Cable A)", true).unwrap();
        assert_eq!(cable_a.pair, Pair::VbCableA);
        assert!(cable_a.capture);
        let cable_b = classify(Some("VB-Audio Cable B"), "CABLE-B Input", false).unwrap();
        assert_eq!(cable_b.pair, Pair::VbCableB);
        assert!(!cable_b.capture);
    }

    #[test]
    fn pick_prefers_vb_cable_and_keeps_incoming_on_a_second_cable() {
        let ends = [
            CableEnd {
                pair: Pair::VbCable,
                capture: false,
            },
            CableEnd {
                pair: Pair::VbCable,
                capture: true,
            },
            CableEnd {
                pair: Pair::SteamMic,
                capture: false,
            },
            CableEnd {
                pair: Pair::SteamMic,
                capture: true,
            },
            CableEnd {
                pair: Pair::SteamSpeakers,
                capture: false,
            },
            CableEnd {
                pair: Pair::SteamSpeakers,
                capture: true,
            },
        ];
        assert_eq!(pick_outgoing(&ends), Some(Pair::VbCable));
        assert_eq!(
            pick_incoming(&ends, Some(Pair::VbCable)),
            Some(Pair::SteamSpeakers)
        );
        assert_eq!(pick_outgoing(&ends[1..3]), None);
        assert_eq!(pick_outgoing(&ends[..1]), None);
        let mixer = classify(Some("VB-Audio Voicemeeter VAIO"), "Aux", true);
        assert_eq!(mixer, None);
        let one_cable = &ends[..2];
        assert_eq!(pick_outgoing(one_cable), Some(Pair::VbCable));
        assert_eq!(pick_incoming(one_cable, Some(Pair::VbCable)), None);
    }
}
