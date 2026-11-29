//! UEFI boot entries and BootNext, on top of the platform's raw variable access.

use crate::platform;
use std::io::{self, ErrorKind};

pub struct BootEntry {
    pub num: u16,
    pub desc: String,
    pub active: bool,
}

fn parse_load_option(data: &[u8]) -> Option<(u32, String)> {
    if data.len() < 8 {
        return None;
    }
    let attrs = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    let units: Vec<u16> = data[6..]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    Some((attrs, String::from_utf16_lossy(&units)))
}

fn u16_list(data: &[u8]) -> Vec<u16> {
    data.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect()
}

pub fn boot_order() -> Vec<u16> {
    platform::read_var("BootOrder").map(|d| u16_list(&d)).unwrap_or_default()
}

pub fn boot_current() -> Option<u16> {
    platform::read_var("BootCurrent").ok().and_then(|d| u16_list(&d).first().copied())
}

fn access_hint(e: io::Error) -> io::Error {
    let hint = if cfg!(windows) {
        "run the terminal as Administrator"
    } else {
        "run as root; is the system booted in UEFI mode?"
    };
    io::Error::new(e.kind(), format!("cannot read UEFI variables: {e} ({hint})"))
}

pub fn entries() -> io::Result<Vec<BootEntry>> {
    // Reading BootOrder first surfaces permission problems with a clear error.
    let mut nums = u16_list(&platform::read_var("BootOrder").map_err(access_hint)?);
    for n in platform::extra_boot_numbers() {
        if !nums.contains(&n) {
            nums.push(n);
        }
    }
    if nums.is_empty() {
        return Err(io::Error::new(
            ErrorKind::NotFound,
            "no UEFI boot entries found (not booted in UEFI mode, or no permission)",
        ));
    }
    let mut out = Vec::new();
    for num in nums {
        if let Ok(data) = platform::read_var(&format!("Boot{num:04X}")) {
            // Missing numbers are normal: Windows has to probe for entries.
            if let Some((attrs, desc)) = parse_load_option(&data) {
                out.push(BootEntry { num, desc, active: attrs & 1 != 0 });
            }
        }
    }
    Ok(out)
}

/// Resolves "0003" or a description substring into a boot entry number.
pub fn resolve(spec: &str) -> io::Result<u16> {
    let spec = spec.trim();
    if spec.len() == 4 {
        if let Ok(n) = u16::from_str_radix(spec, 16) {
            return Ok(n);
        }
    }
    let needle = spec.to_lowercase();
    let list = entries()?;
    let matches: Vec<&BootEntry> =
        list.iter().filter(|e| e.desc.to_lowercase().contains(&needle)).collect();
    // Prefer the first active entry in BootOrder, else the first match.
    matches
        .iter()
        .find(|e| e.active)
        .or(matches.first())
        .map(|e| e.num)
        .ok_or_else(|| {
            io::Error::new(
                ErrorKind::NotFound,
                format!("no UEFI boot entry matches \"{spec}\" (see `tinyagent list-boot`)"),
            )
        })
}

pub fn set_boot_next(num: u16) -> io::Result<()> {
    platform::write_var("BootNext", &num.to_le_bytes()).map_err(access_hint)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_load_option() {
        let mut d = vec![1, 0, 0, 0, 0x10, 0];
        for u in "Limine".encode_utf16().chain([0]) {
            d.extend(u.to_le_bytes());
        }
        d.extend([0x7f, 0xff, 4, 0]); // device path end node
        let (a, s) = parse_load_option(&d).unwrap();
        assert_eq!(a, 1);
        assert_eq!(s, "Limine");
    }
}
