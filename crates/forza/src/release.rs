//! Release tags: their version and which are test builds.  Shared by the Launcher's UPDATE and the installer's package
//! pick, so both skip the same test builds.

pub use semver::Version;

/// A version number: v0.3.0 or kit-0.3.0 -> 0.3.0; 8.2 -> 8.2.0; 0.4.0-rc.1 keeps its pre-release part.  Anything else
/// (a build of a commit: kit-1208d80) -> None.
pub fn parse(tag: &str) -> Option<Version> {
    let rest = tag
        .strip_prefix("kit-")
        .or_else(|| tag.strip_prefix('v'))
        .unwrap_or(tag);
    let (number, tail) = rest
        .find(['-', '+'])
        .map_or((rest, ""), |i| rest.split_at(i));
    let mut parts: Vec<&str> = number.split('.').collect();
    if parts.len() > 3
        || parts
            .iter()
            .any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    while parts.len() < 3 {
        parts.push("0");
    }
    Version::parse(&format!("{}{tail}", parts.join("."))).ok()
}

/// A test build: a tag with a pre-release part (v0.4.0-rc.1).  GitHub's own prerelease flag does not count.
pub fn is_test(tag: &str) -> bool {
    parse(tag).is_some_and(|v| !v.pre.is_empty())
}

/// The release key's minisign public key: the release job signs every release's SHA256SUMS.txt with its secret half
/// (release.yml, job publish; docs/RELEASING.md "Signed SHA256SUMS.txt").
pub const UPDATE_KEY: &str = include_str!("update-key.pub");

/// A release's list of its files' SHA-256, and the asset beside it that holds its signature.
pub const SUMS: &str = "SHA256SUMS.txt";
pub const SUMS_SIG: &str = "SHA256SUMS.txt.minisig";

/// The SHA-256 SHA256SUMS.txt (`sums`) lists for the file `name`, once `sig` proves `key` (the release key,
/// [`UPDATE_KEY`]) signed exactly that list for the release `tag`: no hash is trusted before.  The tag is in the signed
/// (trusted) comment release.yml writes, so another release's signed list put beside this tag is refused.  The error
/// says why.
pub fn signed_sum(
    key: &str,
    sums: &str,
    sig: &str,
    name: &str,
    tag: &str,
) -> Result<String, String> {
    use minisign_verify::{PublicKey, Signature};
    let key = PublicKey::decode(key).map_err(|e| format!("this build has no release key ({e})"))?;
    let sig = Signature::decode(sig).map_err(|e| format!("{SUMS_SIG} is not a signature ({e})"))?;
    key.verify(sums.as_bytes(), &sig, false)
        .map_err(|e| format!("{SUMS} is not the one the release key signed ({e})"))?;
    let comment = sig.trusted_comment();
    if comment != format!("Forza-WCCF {tag} {SUMS}") {
        return Err(format!(
            "{SUMS} was signed for another release than {tag} ({comment})"
        ));
    }
    sum_of(sums, name).ok_or_else(|| format!("{SUMS} has no line for {name}"))
}

/// `name`'s digest in a SHA256SUMS.txt list (`<hex>  <name>`, or `<hex> *<name>` from a binary-mode sha256sum).
pub fn sum_of(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let (hex, file) = l.trim().split_once(' ')?;
        let ok = hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        (ok && file.trim_start().trim_start_matches('*') == name).then(|| hex.to_ascii_lowercase())
    })
}

/// A throwaway key, a list and its signature for the tests of UPDATE and the installer; the key's secret half was not
/// kept (openssl's Ed25519 signs minisign's prehashed form: BLAKE2b-512 of the list).  No build trusts this key.
#[doc(hidden)]
pub mod test_signed {
    pub const KEY: &str = "untrusted comment: minisign public key 0123456789ABCDEF (test only)\n\
                           RWQBI0VniavN7yREobHJwqkk1x/wqvrHLxxJvz/DmV2aGXp16dhOFmcO\n";
    pub const SUMS: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa  Forza-WCCF-2017-18-0.8.0.zip\n\
                            bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb  Forza-WCCF-Installer-0.8.0-windows-x64.exe\n";
    /// `SUMS` signed with `KEY` for the release `TAG`, as release.yml's `minisign -S -t` writes it.
    pub const SIG: &str = "untrusted comment: signature from minisign secret key\n\
        RUQBI0VniavN75myqD4VnxIJPTieT60LSFN4a287NDpBvY17HCEuiTDhP3/CYR4v6ptxVNz1MMw/NwKoEAWdXIUhFeAE48rvFQI=\n\
        trusted comment: Forza-WCCF v0.8.0 SHA256SUMS.txt\n\
        T0Wi3BE6itoPZATajLrgTFk9rzGoYOGJ6ZfMGHSaH6dYtri19wKYaKBitHAZUgvUFBRIAmVthiD/WsXWsfTiDQ==\n";
    /// The same `SUMS` signed with `KEY` for another release, v0.7.9.
    pub const SIG_V079: &str = "untrusted comment: signature from minisign secret key\n\
        RUQBI0VniavN75myqD4VnxIJPTieT60LSFN4a287NDpBvY17HCEuiTDhP3/CYR4v6ptxVNz1MMw/NwKoEAWdXIUhFeAE48rvFQI=\n\
        trusted comment: Forza-WCCF v0.7.9 SHA256SUMS.txt\n\
        +Q3L6FtOkK5zAXi3Owro491eCnCs0GwN0+cmXN+MLegjQ7xCi+0bkBg6a0aPee1SeiUlZpPxZqB16GHH5jTNDQ==\n";
    pub const TAG: &str = "v0.8.0";
    pub const ZIP: &str = "Forza-WCCF-2017-18-0.8.0.zip";
}

#[cfg(test)]
mod tests {
    use super::test_signed::{KEY, SIG, SIG_V079, SUMS, TAG, ZIP};
    use super::*;

    #[test]
    fn a_signed_list_gives_the_files_hash() {
        assert_eq!(signed_sum(KEY, SUMS, SIG, ZIP, TAG), Ok("a".repeat(64)));
        let e = signed_sum(KEY, SUMS, SIG, "other.zip", TAG).unwrap_err();
        assert!(e.contains("no line for other.zip"), "{e}");
    }

    /// A build carrying the placeholder would refuse every update.
    #[test]
    fn the_built_in_release_key_decodes() {
        assert!(minisign_verify::PublicKey::decode(super::UPDATE_KEY).is_ok());
    }

    /// Whoever can replace the release's assets puts their package's hash in the list: the signature no longer fits.
    #[test]
    fn a_changed_list_or_another_key_is_refused() {
        let tampered = SUMS.replacen(&"a".repeat(64), &"c".repeat(64), 1);
        let e = signed_sum(KEY, &tampered, SIG, ZIP, TAG).unwrap_err();
        assert!(e.contains("not the one the release key signed"), "{e}");
        let other = KEY.replace("RWQBI0VniavN7yRE", "RWQBI0VniavN7yRF");
        assert!(signed_sum(&other, SUMS, SIG, ZIP, TAG).is_err());
        assert!(signed_sum(KEY, SUMS, "not a signature", ZIP, TAG).is_err());
        // the placeholder a build without the release key carries
        let e = signed_sum(
            "untrusted comment: no release key yet\n",
            SUMS,
            SIG,
            ZIP,
            TAG,
        )
        .unwrap_err();
        assert!(e.contains("no release key"), "{e}");
    }

    /// #460: whoever can create a release puts an older release's signed list (and its ZIP) beside a higher tag; the
    /// signed comment names the older tag.
    #[test]
    fn another_releases_signed_list_is_refused() {
        assert_eq!(
            signed_sum(KEY, SUMS, SIG_V079, ZIP, "v0.7.9"),
            Ok("a".repeat(64))
        );
        let e = signed_sum(KEY, SUMS, SIG_V079, ZIP, TAG).unwrap_err();
        assert!(e.contains("signed for another release than v0.8.0"), "{e}");
    }

    #[test]
    fn binary_mode_lines_and_capitals_are_read() {
        let list = format!("{} *{ZIP}\r\n", "AB".repeat(32));
        assert_eq!(sum_of(&list, ZIP), Some("ab".repeat(32)));
        assert_eq!(sum_of(&list, "Forza-WCCF-2017-18-0.8.zip"), None);
    }
}
