//! What a network player is called in the picker. Devices often put their
//! address, serial or id in their own name ("10.0.0.9 - Sonos Five -
//! RINCON_..."), and a model code where a model name should be
//! ("QN55XX00ABCDEF"). Neither means anything to a listener, so both are
//! taken out here.

use std::net::IpAddr;

use crate::remote::types::PlayerKind;

/// An address, id or serial: an IP address, a Sonos id, a UUID, a hardware
/// address, or a long run of hex digits.
fn is_noise(word: &str) -> bool {
    let w = word.trim_matches(|c: char| matches!(c, '(' | ')' | '[' | ']' | ',' | ';'));
    if w.is_empty() {
        return true;
    }
    if w.parse::<IpAddr>().is_ok() || w.rsplit_once(':').is_some_and(|(ip, port)| ip.parse::<IpAddr>().is_ok() && port.parse::<u16>().is_ok()) {
        return true;
    }
    let lower = w.to_ascii_lowercase();
    if lower.starts_with("rincon_") || lower.starts_with("uuid:") {
        return true;
    }
    let hex: String = w.chars().filter(|c| !matches!(c, ':' | '-')).collect();
    let all_hex = !hex.is_empty() && hex.chars().all(|c| c.is_ascii_hexdigit());
    // A hardware address (aa:bb:cc:dd:ee:ff) or UUID, or 12+ hex digits.
    all_hex && hex.chars().any(|c| c.is_ascii_digit()) && hex.len() >= 12
}

/// The name without addresses or ids. None when nothing else is left.
pub fn clean(name: &str) -> Option<String> {
    let parts: Vec<String> = name
        .split(" - ")
        .map(|part| part.split_whitespace().filter(|w| !is_noise(w)).collect::<Vec<_>>().join(" "))
        .map(|p| p.trim_matches(|c: char| c == '-' || c == '|' || c.is_whitespace()).to_string())
        .filter(|p| !p.is_empty())
        .collect();
    let out = parts.join(" - ");
    (!out.is_empty()).then_some(out)
}

/// A maker's part number rather than a name: one long word of capitals and
/// digits ("QN55XX00ABCDEF", "OLED55C1PUB").
pub fn is_model_code(model: &str) -> bool {
    let m = model.trim();
    m.len() >= 10
        && !m.contains(' ')
        && m.chars().any(|c| c.is_ascii_digit())
        && m.chars().any(|c| c.is_ascii_uppercase())
        && m.chars().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '/' | '.'))
}

/// The maker's short name ("Samsung Electronics" is Samsung, "Sonos, Inc."
/// is Sonos).
pub fn brand(maker: &str) -> Option<String> {
    let first = maker.split_whitespace().next()?.trim_matches(|c: char| !c.is_alphanumeric());
    (!first.is_empty()).then(|| first.to_string())
}

/// TV or speaker, from the words a device describes itself with.
pub fn kind(words: &[&str]) -> PlayerKind {
    let hay = words.join(" ").to_lowercase();
    let tv = hay
        .split(|c: char| !c.is_alphanumeric())
        .any(|w| matches!(w, "tv" | "television" | "bravia" | "smarttv" | "androidtv" | "googletv" | "firetv" | "appletv" | "webos" | "tizen"));
    if tv { PlayerKind::Tv } else { PlayerKind::Speaker }
}

/// The line under the name: the model when it's a name people know, else
/// the maker and what it is ("Samsung TV").
pub fn product(model: Option<&str>, maker: Option<&str>, kind: PlayerKind) -> String {
    if let Some(m) = model.and_then(clean).filter(|m| !is_model_code(m)) {
        return m;
    }
    let what = if kind == PlayerKind::Tv { "TV" } else { "speaker" };
    match maker.and_then(brand) {
        Some(b) => format!("{b} {what}"),
        None if kind == PlayerKind::Tv => "TV".into(),
        None => "Speaker".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_ids_come_out_of_names() {
        assert_eq!(clean("10.0.0.9 - Sonos Five - RINCON_000E58AABBCC01400").as_deref(), Some("Sonos Five"));
        assert_eq!(clean("Den Receiver (10.1.2.3)").as_deref(), Some("Den Receiver"));
        assert_eq!(clean("Kitchen 10.0.0.4:1400").as_deref(), Some("Kitchen"));
        assert_eq!(clean("Speaker 00:11:22:AA:BB:CC").as_deref(), Some("Speaker"));
        assert_eq!(clean("Attic uuid:5f9ec1b3-ed3e-4b7a-9f3e-0123456789ab").as_deref(), Some("Attic"));
        assert_eq!(clean("Player 0123456789abcdef").as_deref(), Some("Player"));
        assert_eq!(clean("10.0.0.9 - RINCON_000E58AABBCC01400"), None);
        // Names people chose stay as they are.
        assert_eq!(clean("55\" Den TV").as_deref(), Some("55\" Den TV"));
        assert_eq!(clean("Kitchen & Den").as_deref(), Some("Kitchen & Den"));
        assert_eq!(clean("Living Room - Upstairs").as_deref(), Some("Living Room - Upstairs"));
        assert_eq!(clean("Studio 54").as_deref(), Some("Studio 54"));
        assert_eq!(clean("Cafe BEEF").as_deref(), Some("Cafe BEEF"));
    }

    #[test]
    fn model_codes_become_the_maker_and_what_it_is() {
        assert!(is_model_code("QN55XX00ABCDEF"));
        assert!(is_model_code("OLED55C1PUB"));
        assert!(!is_model_code("Sonos Era 100"));
        assert!(!is_model_code("AV-100"));
        assert!(!is_model_code("RX-V685"));
        assert_eq!(product(Some("QN55XX00ABCDEF"), Some("Samsung Electronics"), PlayerKind::Tv), "Samsung TV");
        assert_eq!(product(Some("OLED55C1PUB"), Some("LG Electronics."), PlayerKind::Tv), "LG TV");
        assert_eq!(product(Some("Sonos Era 100"), Some("Sonos, Inc."), PlayerKind::Speaker), "Sonos Era 100");
        assert_eq!(product(None, Some("Maker"), PlayerKind::Speaker), "Maker speaker");
        assert_eq!(product(None, None, PlayerKind::Speaker), "Speaker");
        assert_eq!(product(None, None, PlayerKind::Tv), "TV");
    }

    #[test]
    fn tvs_are_told_from_speakers() {
        assert_eq!(kind(&["55\" Den TV", "QN55XX00ABCDEF", "Samsung TV DMR"]), PlayerKind::Tv);
        assert_eq!(kind(&["Living Room", "BRAVIA KD-55"]), PlayerKind::Tv);
        assert_eq!(kind(&["Den Receiver", "AV-100"]), PlayerKind::Speaker);
        assert_eq!(kind(&["Attic", "AndroidTV"]), PlayerKind::Tv);
        assert_eq!(kind(&["Hall", "FireTV Stick"]), PlayerKind::Tv);
        // "tv" inside another word isn't a TV.
        assert_eq!(kind(&["Hi-Fi Stereo", "ATV-free amp", "Activity"]), PlayerKind::Speaker);
    }
}
