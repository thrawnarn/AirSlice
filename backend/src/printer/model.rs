//! Which model a printer is, from its serial number. A wrong profile makes G-code
//! for another machine: an A1's start moves run an A1 mini's head into its frame.

use crate::models::Printer;

/// Serial number starts, by OrcaSlicer's `printer_model`. Only those that several
/// sources agree on: 093/094 (H2S, H2D, early H2C) don't, and an unknown one is let through.
const PREFIXES: [(&str, &str); 8] = [
    ("00M", "Bambu Lab X1 Carbon"),
    ("03W", "Bambu Lab X1E"),
    ("01P", "Bambu Lab P1S"),
    ("01S", "Bambu Lab P1P"),
    ("030", "Bambu Lab A1 mini"),
    ("039", "Bambu Lab A1"),
    ("22E", "Bambu Lab P2S"),
    ("31B", "Bambu Lab H2C"),
];

pub fn from_serial(serial: &str) -> Option<&'static str> {
    PREFIXES.iter().find(|(prefix, _)| serial.starts_with(prefix)).map(|(_, model)| *model)
}

/// The serial number starts of a model, for the form to pick the profile by.
pub fn serial_prefixes(model: &str) -> Vec<&'static str> {
    PREFIXES.iter().filter(|(_, m)| m.eq_ignore_ascii_case(model)).map(|(prefix, _)| *prefix).collect()
}

/// X1 and P1 printers have the same bed and travel, and a P1P with an enclosure
/// is often set up as a P1S.
fn same_machine(a: &str, b: &str) -> bool {
    let family = |m: &str| match m.trim().to_lowercase().as_str() {
        "bambu lab x1" | "bambu lab x1 carbon" | "bambu lab x1e" | "bambu lab p1p" | "bambu lab p1s" => "x1/p1".to_string(),
        other => other.to_string(),
    };
    family(a) == family(b)
}

/// Why this profile can't be right for the printer with this serial number.
pub fn wrong_profile(serial: &str, profile_model: &str) -> Option<String> {
    let model = from_serial(serial)?;
    (!profile_model.is_empty() && !same_machine(model, profile_model)).then(|| {
        format!("The serial number says this is a {model}, but the printer profile is for a {profile_model}. Choose the {model} profile under Settings → Printers: the wrong one can run the print head into the frame.")
    })
}

/// Why a file sliced for `file_model` can't be printed on this printer.
pub fn wrong_file(printer: &Printer, file_model: &str) -> Option<String> {
    let model = from_serial(&printer.serial)?;
    (!same_machine(model, file_model)).then(|| {
        format!("This file is sliced for a {file_model}, but {} is a {model}. Slice the model again for it: this file can run the print head into the frame.", printer.name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_profile_for_another_machine_is_noticed() {
        assert_eq!(from_serial("0300AA000000000"), Some("Bambu Lab A1 mini"));
        assert_eq!(serial_prefixes("Bambu Lab A1"), ["039"]);
        assert!(wrong_profile("0300AA000000000", "Bambu Lab A1").is_some());
        assert!(wrong_profile("03900A000000000", "Bambu Lab A1 mini").is_some());
        assert!(wrong_profile("0300AA000000000", "Bambu Lab A1 mini").is_none());
        // Same bed and travel.
        assert!(wrong_profile("01S00A000000000", "Bambu Lab P1S").is_none());
        assert!(wrong_profile("01P00A000000000", "Bambu Lab A1").is_some());
        // Not known: a person's choice stands.
        assert!(wrong_profile("09400A000000000", "Bambu Lab H2D").is_none());
        assert!(wrong_profile("TEST", "Bambu Lab A1").is_none());
        assert!(wrong_profile("0300AA000000000", "").is_none());
    }
}
