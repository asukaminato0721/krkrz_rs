//! Read-only discovery of mounted optical media labels for `Storages.searchCD`.
use std::path::Path;

/// A validated non-empty optical volume label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VolumeLabel<'a>(&'a str);

impl<'a> VolumeLabel<'a> {
    pub(crate) fn new(raw: &'a str) -> Option<Self> {
        (!raw.is_empty()).then_some(Self(raw))
    }

    pub(crate) fn matches(self, candidate: &str) -> bool {
        self.0.eq_ignore_ascii_case(candidate)
    }
}

/// Search mounted optical drives/media for a matching volume label.
/// Returns the mount path when found, or an empty string otherwise.
pub(crate) fn search_cd(volume: &str) -> String {
    let Some(target) = VolumeLabel::new(volume) else {
        return String::new();
    };
    search_cd_platform(target).unwrap_or_default()
}

#[cfg(target_os = "linux")]
#[derive(Clone, Debug, PartialEq, Eq)]
struct OpticalMount {
    source: String,
    target: String,
}

#[cfg(target_os = "linux")]
fn search_cd_platform(volume: VolumeLabel<'_>) -> Option<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    parse_optical_mounts(&mounts)
        .into_iter()
        .find(|mount| {
            mount_volume_label(Path::new(&mount.source))
                .is_some_and(|label| volume.matches(&label))
        })
        .map(|mount| mount.target)
}

#[cfg(not(target_os = "linux"))]
fn search_cd_platform(_volume: VolumeLabel<'_>) -> Option<String> {
    None
}

#[cfg(target_os = "linux")]
fn parse_optical_mounts(proc_mounts: &str) -> Vec<OpticalMount> {
    proc_mounts
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_ascii_whitespace();
            let source = fields.next()?;
            let target = fields.next()?;
            let fstype = fields.next()?;
            is_optical_fstype(fstype).then(|| OpticalMount {
                source: unescape_mount_field(source),
                target: unescape_mount_field(target),
            })
        })
        .collect()
}

#[cfg(target_os = "linux")]
fn is_optical_fstype(fstype: &str) -> bool {
    fstype.eq_ignore_ascii_case("iso9660") || fstype.eq_ignore_ascii_case("udf")
}

#[cfg(target_os = "linux")]
fn unescape_mount_field(field: &str) -> String {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && let Some(decoded) = parse_octal_byte(bytes[i + 1], bytes[i + 2], bytes[i + 3])
        {
            out.push(decoded);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "linux")]
fn parse_octal_byte(a: u8, b: u8, c: u8) -> Option<u8> {
    let d0 = a.checked_sub(b'0').filter(|&d| d < 8)? as u16;
    let d1 = b.checked_sub(b'0').filter(|&d| d < 8)? as u16;
    let d2 = c.checked_sub(b'0').filter(|&d| d < 8)? as u16;
    u8::try_from((d0 << 6) | (d1 << 3) | d2).ok()
}

#[cfg(target_os = "linux")]
fn mount_volume_label(source: &Path) -> Option<String> {
    udev_label_for_device(source)
        .or_else(|| by_label_symlink_match(source))
        .or_else(|| iso9660_volume_label(source))
}

#[cfg(target_os = "linux")]
fn linux_major_minor(rdev: u64) -> (u32, u32) {
    let major = (((rdev >> 8) & 0xfff) | ((rdev >> 32) & !0xfff)) as u32;
    let minor = ((rdev & 0xff) | ((rdev >> 12) & !0xff)) as u32;
    (major, minor)
}

#[cfg(target_os = "linux")]
fn udev_label_for_device(source: &Path) -> Option<String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let metadata = std::fs::metadata(source).ok()?;
    if !metadata.file_type().is_block_device() {
        return None;
    }
    let (major, minor) = linux_major_minor(metadata.rdev());
    let path = format!("/run/udev/data/b{major}:{minor}");
    let content = std::fs::read_to_string(path).ok()?;
    parse_udev_label(&content)
}

#[cfg(target_os = "linux")]
fn parse_udev_label(content: &str) -> Option<String> {
    let encoded = content
        .lines()
        .find_map(|line| line.strip_prefix("E:ID_FS_LABEL_ENC="))
        .map(decode_udev_hex);
    encoded.or_else(|| {
        content
            .lines()
            .find_map(|line| line.strip_prefix("E:ID_FS_LABEL="))
            .map(ToOwned::to_owned)
    })
}

#[cfg(target_os = "linux")]
fn decode_udev_hex(encoded: &str) -> String {
    let bytes = encoded.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'x'
            && let Some(decoded) = parse_hex_byte(bytes[i + 2], bytes[i + 3])
        {
            out.push(decoded);
            i += 4;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(target_os = "linux")]
fn parse_hex_byte(hi: u8, lo: u8) -> Option<u8> {
    let nibble = |b: u8| match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    };
    Some((nibble(hi)? << 4) | nibble(lo)?)
}

#[cfg(target_os = "linux")]
fn by_label_symlink_match(source: &Path) -> Option<String> {
    let canonical_source = std::fs::canonicalize(source).ok()?;
    let entries = std::fs::read_dir("/dev/disk/by-label").ok()?;
    entries.flatten().find_map(|entry| {
        let target = std::fs::canonicalize(entry.path()).ok()?;
        (target == canonical_source)
            .then(|| decode_udev_hex(&entry.file_name().to_string_lossy()))
    })
}

#[cfg(target_os = "linux")]
fn iso9660_volume_label(source: &Path) -> Option<String> {
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(source).ok()?;
    file.seek(SeekFrom::Start(16 * 2048)).ok()?;
    let mut pvd = [0u8; 72];
    file.read_exact(&mut pvd).ok()?;
    parse_iso9660_pvd_label(&pvd)
}

#[cfg(target_os = "linux")]
fn parse_iso9660_pvd_label(pvd: &[u8; 72]) -> Option<String> {
    (&pvd[0..7] == b"\x01CD001\x01").then(|| {
        let raw = &pvd[40..72];
        let end = raw
            .iter()
            .rposition(|&b| b != b' ' && b != 0)
            .map_or(0, |i| i + 1);
        String::from_utf8_lossy(&raw[..end]).into_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn volume_label_rejects_empty_and_matches_case_insensitively() {
        assert!(VolumeLabel::new("").is_none());
        let label = VolumeLabel::new("MAIKA1002").unwrap();
        assert!(label.matches("maika1002"));
        assert!(label.matches("MAIKA1002"));
        assert!(!label.matches("MAIKA1001"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_optical_mounts_and_unescapes_paths() {
        let proc_mounts = "\
/dev/nvme0n1p1 / ext4 rw,relatime 0 0\n\
/dev/sr0 /run/media/w/DISC\\040ONE iso9660 ro,nosuid 0 0\n\
/dev/loop0 /mnt/dvd udf ro 0 0\n";
        let mounts = parse_optical_mounts(proc_mounts);
        assert_eq!(
            mounts,
            vec![
                OpticalMount {
                    source: "/dev/sr0".into(),
                    target: "/run/media/w/DISC ONE".into(),
                },
                OpticalMount {
                    source: "/dev/loop0".into(),
                    target: "/mnt/dvd".into(),
                },
            ]
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn parses_udev_and_iso9660_labels() {
        let udev = "E:ID_FS_LABEL=DISC_ONE\nE:ID_FS_LABEL_ENC=DISC\\x20ONE\n";
        assert_eq!(parse_udev_label(udev).as_deref(), Some("DISC ONE"));
        assert_eq!(
            parse_udev_label("E:ID_FS_LABEL=MAIKA1002\n").as_deref(),
            Some("MAIKA1002")
        );

        let mut pvd = [b' '; 72];
        pvd[..7].copy_from_slice(b"\x01CD001\x01");
        pvd[40..49].copy_from_slice(b"MAIKA1002");
        assert_eq!(parse_iso9660_pvd_label(&pvd).as_deref(), Some("MAIKA1002"));

        pvd[0] = 0;
        assert_eq!(parse_iso9660_pvd_label(&pvd), None);
    }
}
