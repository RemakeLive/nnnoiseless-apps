pub const MIC: &str = "Steam Streaming Microphone";
pub const SPEAKERS: &str = "Steam Streaming Speakers";

// WASAPI exposes the interface name separately from the localized endpoint
// label. Some devices only supply a label such as "Altavoces (…)".
pub fn identify(driver: Option<&str>, label: &str) -> Option<&'static str> {
    let interface = driver.filter(|name| !name.is_empty()).unwrap_or_else(|| {
        label
            .strip_suffix(')')
            .and_then(|s| s.rsplit_once('('))
            .map_or(label, |(_, name)| name)
    });
    // Windows may prefix a reconnected device with a numeric instance.
    let name = match interface.split_once(" - ") {
        Some((instance, name)) if instance.parse::<u32>().is_ok() => name,
        _ => interface,
    };
    [MIC, SPEAKERS]
        .into_iter()
        .find(|cable| name.eq_ignore_ascii_case(cable))
}

#[test]
fn identify_steam_cables_by_interface_or_localized_label() {
    assert_eq!(identify(Some(MIC), "Entrada"), Some(MIC));
    assert_eq!(
        identify(None, "Altavoces (2 - Steam Streaming Speakers)"),
        Some(SPEAKERS)
    );
    assert_eq!(identify(None, "Steam Streaming Microphone"), Some(MIC));
    assert_eq!(
        identify(Some("USB Audio"), "Steam Streaming Microphone"),
        None
    );
    assert_eq!(identify(None, "Other Steam Streaming Speakers"), None);
}
