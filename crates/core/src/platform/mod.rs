//! Everything that depends on the operating system. Production use is Windows;
//! the Unix half exists so that the engine can be developed and tested anywhere.

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GroupIo {
    pub read: u64,
    pub written: u64,
}

#[derive(Debug)]
pub enum ShareError {
    /// The server refused the user or the password.
    Login(String),
    Other(String),
}

impl std::fmt::Display for ShareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (Self::Login(s) | Self::Other(s)) = self;
        f.write_str(s)
    }
}
impl std::error::Error for ShareError {}

pub fn same_mac(a: &str, b: &str) -> bool {
    let hex = |s: &str| s.chars().filter(char::is_ascii_hexdigit).map(|c| c.to_ascii_uppercase()).collect::<String>();
    let (a, b) = (hex(a), hex(b));
    a.len() == 12 && a == b
}

pub(crate) fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = u32::from_be_bytes([0, c[0], *c.get(1).unwrap_or(&0), *c.get(2).unwrap_or(&0)]);
        for i in 0..4 {
            s.push(if i <= c.len() { T[(n >> (18 - 6 * i)) as usize & 63] as char } else { '=' });
        }
    }
    s
}

pub(crate) fn unbase64(s: &str) -> Option<Vec<u8>> {
    let s = s.trim().trim_end_matches('=');
    let (mut out, mut acc, mut bits) = (Vec::with_capacity(s.len() * 3 / 4), 0u32, 0);
    for c in s.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    Some(out)
}

/// The id that the maker gave the computer, from the SMBIOS tables. Many boards have none,
/// or all the same one.
#[cfg_attr(not(windows), allow(dead_code))]
fn smbios_uuid(mut t: &[u8]) -> Option<String> {
    while t.len() >= 4 {
        let (kind, len) = (t[0], t[1] as usize);
        if len < 4 || len > t.len() {
            return None;
        }
        if kind == 1 && len >= 24 {
            let u = &t[8..24];
            let id: String = u.iter().map(|b| format!("{b:02x}")).collect();
            let fake = u.iter().all(|b| *b == u[0]) || id == "00020003000400050006000700080009";
            return (!fake).then_some(id);
        }
        // Texts follow, and end with two zeros
        let end = t[len..].windows(2).position(|w| w == [0, 0])?;
        t = &t[len + end + 2..];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_matches_known_values() {
        for (p, e) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64(p.as_bytes()), e);
            assert_eq!(unbase64(e).unwrap(), p.as_bytes());
        }
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(unbase64(&base64(&all)).unwrap(), all);
        assert!(unbase64("a b").is_none());
    }

    #[test]
    fn mac_formats_compare_equal() {
        assert!(same_mac("00-1a-2B-3c-4D-5e", "00:1A:2B:3C:4D:5E"));
        assert!(!same_mac("", ""));
        assert!(!same_mac("00-1a-2B-3c-4D-5e", "00:1A:2B:3C:4D:5F"));
    }
    #[test]
    fn the_id_is_read_from_the_smbios_tables() {
        let table = |uuid: [u8; 16]| {
            let mut t = vec![0, 6, 0, 0, 1, 0];
            t.extend(*b"Maker\0\0");
            t.extend([1, 27, 1, 0, 1, 2, 3, 4]);
            t.extend(uuid);
            t.extend([6, 0, 0, 0, 0]);
            t
        };
        let mut uuid = [7; 16];
        assert_eq!(super::smbios_uuid(&table(uuid)), None);
        uuid[0] = 0xAB;
        assert_eq!(super::smbios_uuid(&table(uuid)).unwrap(), format!("ab{}", "07".repeat(15)));
        assert_eq!(super::smbios_uuid(&table(uuid)[..20]), None);
        assert_eq!(super::smbios_uuid(&[]), None);
    }
}
