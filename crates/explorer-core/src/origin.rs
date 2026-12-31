//! Where a file came from and whether it is what its name says: the mark that browsers and mail
//! programs leave on a download, names and contents that hide a program, and what its signature
//! tells. Reading is in `explorer-sys`; nothing here asks the internet.

/// How much of a file's start [`disguise`] wants to see.
pub const HEAD: usize = 4096;

/// A download's `Zone.Identifier` stream (its "Mark of the Web").
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Mark {
    /// 3 = internet, 4 = restricted sites, 2 = trusted, 1 = local network.
    pub zone: Option<u32>,
    /// The address the file itself came from.
    pub url: Option<String>,
    /// The page that linked to it.
    pub page: Option<String>,
}

impl Mark {
    pub fn parse(text: &str) -> Self {
        let value = |key: &str| {
            text.lines().find_map(|l| {
                let (k, v) = l.split_once('=')?;
                let v = v.trim();
                (k.trim().eq_ignore_ascii_case(key) && !v.is_empty()).then(|| v.to_owned())
            })
        };
        Self { zone: crate::parse_zone_id(text), url: value("HostUrl"), page: value("ReferrerUrl") }
    }

    /// From the internet, as far as the mark tells.
    pub fn downloaded(&self) -> bool {
        self.zone.is_some_and(|z| z >= 3)
    }

    /// "github.com", or "files.example.net, linked from example.com" when the page and the file
    /// are on different sites. `None` when the mark names no site.
    pub fn site(&self) -> Option<String> {
        let (file, page) = (self.url.as_deref().and_then(site_of), self.page.as_deref().and_then(site_of));
        match (file, page) {
            (Some(f), Some(p)) if f != p => Some(format!("{f}, linked from {p}")),
            (Some(f), _) => Some(f),
            (None, Some(p)) => Some(format!("a page on {p}")),
            (None, None) => None,
        }
    }

    /// One line for the menu and the details pane; `None` for a file that wasn't downloaded.
    pub fn line(&self) -> Option<String> {
        match self.site() {
            Some(s) => Some(format!("From {s}")),
            None => self.downloaded().then(|| "From the internet".to_owned()),
        }
    }
}

/// The host in a web address, without "www.", a user name or a port. As it is written: an address
/// in another script stays in its `xn--` form, so a look-alike shows.
pub fn site_of(url: &str) -> Option<String> {
    let url = url.strip_prefix("blob:").unwrap_or(url);
    let (scheme, rest) = url.split_once("://")?;
    if !["http", "https", "ftp"].iter().any(|s| scheme.eq_ignore_ascii_case(s)) {
        return None;
    }
    let authority = rest.split(['/', '\\', '?', '#']).next()?;
    let host = authority.rsplit('@').next()?;
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next()?,
        None => host.split(':').next()?,
    };
    let host = host.trim_end_matches('.').to_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    (!host.is_empty()).then(|| host.to_owned())
}

/// Endings that Windows runs.
const PROGRAMS: [&str; 10] = ["exe", "scr", "com", "pif", "msi", "hta", "vbs", "vbe", "jse", "wsf"];
/// Scripts people also write themselves, so they only count in a download.
const SCRIPTS: [&str; 5] = ["bat", "cmd", "js", "ps1", "wsh"];
/// Endings of files that are never programs.
const DOCUMENTS: [&str; 27] = [
    "pdf", "doc", "docx", "rtf", "odt", "txt", "xls", "xlsx", "csv", "ppt", "pptx", "jpg", "jpeg", "png", "gif", "bmp",
    "webp", "heic", "mp3", "wav", "flac", "m4a", "mp4", "mkv", "avi", "mov", "epub",
];
/// The same, but self-extracting ones are honestly called "tools.zip.exe".
const ARCHIVES: [&str; 4] = ["zip", "rar", "7z", "apk"];

fn has(list: &[&str], ext: &str) -> bool {
    list.iter().any(|e| ext.eq_ignore_ascii_case(e))
}

/// Why a file that runs may pass for something else, in one sentence. `head` is the start of the
/// file ([`HEAD`] bytes, or fewer).
pub fn disguise(name: &str, head: &[u8], downloaded: bool) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.').unwrap_or((name, ""));
    if has(&DOCUMENTS, ext) || has(&ARCHIVES, ext) {
        return is_program(head).then(|| format!("This is a program, although its name says {}", ext.to_uppercase()));
    }
    if !has(&PROGRAMS, ext) && !(downloaded && has(&SCRIPTS, ext)) {
        return None;
    }
    // Characters that turn the direction of writing around: "gpj.exe" can be made to read "exe.jpg".
    if name.contains(|c| matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')) {
        return Some(format!("This is a program: hidden characters in its name disguise the ending .{ext}"));
    }
    if stem.ends_with("     ") {
        return Some(format!("This is a program: spaces in its name push the ending .{ext} out of sight"));
    }
    let fake = stem.trim_end().rsplit_once('.').map(|(_, e)| e).filter(|e| has(&DOCUMENTS, e))?;
    Some(format!("This is a program, not {}: its name ends in .{ext}", fake.to_uppercase()))
}

/// A Windows program (or library) by its first bytes: the DOS header and the PE header it points to.
fn is_program(head: &[u8]) -> bool {
    let Some(at) = head.get(0x3C..0x40).and_then(|b| b.try_into().ok()).map(u32::from_le_bytes) else { return false };
    let at = at as usize;
    head.starts_with(b"MZ") && at.checked_add(4).and_then(|end| head.get(at..end)) == Some(b"PE\0\0")
}

/// Files that can carry a signature Windows checks.
pub fn can_be_signed(ext: &str) -> bool {
    has(
        &["exe", "msi", "msix", "appx", "msixbundle", "appxbundle", "dll", "sys", "scr", "com", "cpl", "ocx", "ps1"],
        ext,
    )
}

/// What a file's digital signature says. The name is the signer's, as in its certificate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Signature {
    None,
    Signed(String),
    /// The file isn't what the signer signed any more.
    Changed,
    Expired(String),
    Revoked(String),
    /// Signed with a certificate this PC doesn't trust, often a home-made one.
    Untrusted(String),
}

impl Signature {
    pub fn line(&self) -> String {
        let by = |who: &str| if who.is_empty() { String::new() } else { format!(" by {who}") };
        match self {
            Self::None => "Not signed".into(),
            Self::Signed(who) => format!("Signed{}", by(who)),
            Self::Changed => "Changed after it was signed".into(),
            Self::Expired(who) => format!("Signed{}, with a certificate that has expired", by(who)),
            Self::Revoked(who) => format!("Signed{}, with a certificate that was withdrawn", by(who)),
            Self::Untrusted(who) => format!("Signed{}, but Windows doesn't trust the certificate", by(who)),
        }
    }

    /// Worth a warning, not just a remark.
    pub fn bad(&self) -> bool {
        matches!(self, Self::Changed | Self::Revoked(_))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks() {
        let m = Mark::parse(
            "[ZoneTransfer]\r\nZoneId=3\r\nReferrerUrl=https://github.com/a/b/releases\r\nHostUrl=https://dl.example.net/x?t=1\r\n",
        );
        assert!(m.downloaded());
        assert_eq!(m.line().as_deref(), Some("From dl.example.net, linked from github.com"));
        let same = Mark::parse("ZoneId=3\nHostUrl=https://www.a.vn/f\nReferrerUrl=https://a.vn/");
        assert_eq!(same.line().as_deref(), Some("From a.vn"));
        // What browsers write in a private window, and a mail program.
        let private = Mark::parse("[ZoneTransfer]\nZoneId=3\nHostUrl=about:internet\n");
        assert_eq!(private.line().as_deref(), Some("From the internet"));
        assert_eq!(Mark::parse("ZoneId=3\nReferrerUrl=https://a.vn/").line().as_deref(), Some("From a page on a.vn"));
        // Not a download.
        assert_eq!(Mark::parse("").line(), None);
        assert_eq!(Mark::parse("[ZoneTransfer]\nZoneId=0\n").line(), None);
        assert_eq!(Mark::parse("ZoneId=3\nHostUrl=\n").url, None);
    }

    #[test]
    fn sites() {
        for (url, site) in [
            ("https://www.Example.com:8443/a?b#c", Some("example.com")),
            ("https://github.com@evil.example/x", Some("evil.example")),
            ("https://evil.example\\@github.com/x", Some("evil.example")),
            ("blob:https://mail.google.com/1234", Some("mail.google.com")),
            ("http://[2001:db8::1]:80/x", Some("2001:db8::1")),
            ("https://xn--ggle-55da.com/", Some("xn--ggle-55da.com")),
            ("data:text/plain,hi", None),
            ("file:///C:/x", None),
            ("about:internet", None),
            ("https:///x", None),
        ] {
            assert_eq!(site_of(url).as_deref(), site, "{url}");
        }
    }

    fn program() -> Vec<u8> {
        let mut b = vec![0u8; 0x100];
        b[..2].copy_from_slice(b"MZ");
        b[0x3C] = 0x80;
        b[0x80..0x84].copy_from_slice(b"PE\0\0");
        b
    }

    #[test]
    fn disguises() {
        let p = program();
        let says = |name: &str, head: &[u8], dl: bool| disguise(name, head, dl).unwrap_or_default();
        assert_eq!(says("hóa đơn.pdf", &p, false), "This is a program, although its name says PDF");
        assert_eq!(says("invoice.PDF.exe", &p, false), "This is a program, not PDF: its name ends in .exe");
        assert!(says("photo\u{202E}gpj.exe", &p, false).contains("hidden characters"));
        assert!(says("photo.jpg          .scr", &[], false).contains("spaces"));
        assert!(says("notes.txt.bat", b"@echo", true).contains("not TXT"));
        for (name, head, dl) in [
            ("setup.exe", &p[..], true),
            ("Git-2.52.0-64-bit.exe", &p[..], true),
            // Self-extracting archives are often named like this.
            ("tools.zip.exe", &p[..], true),
            ("real.pdf", b"%PDF-1.7", true),
            // Text that happens to begin with MZ, and a file too short to tell.
            ("MZ.txt", b"MZ is a book. It goes on for a while so that there is something at 0x3c....", true),
            ("a.txt", b"MZ", true),
            ("notes.txt.bat", b"@echo", false),
            ("jquery.min.js", b"", true),
            ("library.node", &p[..], true),
            ("no extension", &p[..], true),
            ("", b"", true),
        ] {
            assert_eq!(disguise(name, head, dl), None, "{name}");
        }
        // A header that points outside what was read.
        let mut far = program();
        far[0x3C..0x40].copy_from_slice(&u32::MAX.to_le_bytes());
        assert_eq!(disguise("a.pdf", &far, true), None);
    }

    #[test]
    fn signature_wording() {
        assert_eq!(Signature::Signed("GitHub, Inc.".into()).line(), "Signed by GitHub, Inc.");
        assert_eq!(Signature::Signed(String::new()).line(), "Signed");
        assert!(Signature::Changed.bad() && !Signature::None.bad());
        assert!(can_be_signed("EXE") && !can_be_signed("pdf"));
    }
}
