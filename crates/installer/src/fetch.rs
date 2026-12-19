//! The newest 2017-18 package from the project's GitHub releases: pick the release, download over HTTPS with Windows' own
//! curl (the Launcher's UPDATE does the same, `forza::curl`), check the SHA-256 the release key signed and refuse a
//! mismatch.
use crate::err::InstallError as E;
use anyhow::{Result, ensure};
use forza::release::{SUMS, SUMS_SIG};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

pub const API: &str = "https://api.github.com/repos/Forza-WCCF/Forza-WCCF/releases?per_page=30";
/// Only the 2017-18 edition publishes a package.
pub const PREFIX_1718: &str = "Forza-WCCF-2017-18-";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// "v0.2.0": the release's tag; its signed SHA256SUMS.txt names it.
    pub tag: String,
    /// "0.2.0": the zip's name between the prefix and ".zip", the tag without its `v`.
    pub version: String,
    pub zip_name: String,
    pub zip_url: String,
    pub zip_size: u64,
    pub sums_url: String,
    /// SHA256SUMS.txt.minisig, the release key's signature on SHA256SUMS.txt.
    pub sig_url: String,
}

fn https(a: &Value) -> Option<String> {
    let u = a["browser_download_url"].as_str()?;
    u.starts_with("https://").then(|| u.to_owned())
}

/// The non-draft releases by version that have `<prefix><tag without v>.zip` (the tag's own package, as the Launcher's
/// UPDATE takes it), SHA256SUMS.txt and its signature, newest first: a release from before signed updates (0.7.x) is
/// skipped, the installer could only refuse it.  A test build (a tag with a pre-release part,
/// `forza::release::is_test`) is skipped, as the Launcher's UPDATE skips it; GitHub's own prerelease flag does not
/// count.  A tag that is no version is skipped too.
fn packages(json: &str, prefix: &str) -> Result<Vec<Package>> {
    let list: Vec<Value> = serde_json::from_str(json).map_err(|e| E::Download {
        detail: format!("not a list of releases ({e})"),
    })?;
    let mut found: Vec<(forza::release::Version, Package)> = Vec::new();
    for r in list.iter().filter(|r| r["draft"].as_bool() != Some(true)) {
        let tag = r["tag_name"].as_str().unwrap_or("");
        let Some(v) = forza::release::parse(tag).filter(|_| !forza::release::is_test(tag)) else {
            continue;
        };
        let assets = r["assets"].as_array().map_or(&[][..], |a| a);
        let name = |a: &Value| a["name"].as_str().unwrap_or("").to_owned();
        let version = tag.strip_prefix('v').unwrap_or(tag).to_owned();
        let zip_name = format!("{prefix}{version}.zip");
        let asset = |n: &str| assets.iter().find(|a| name(a) == n);
        let (Some(zip), Some(sums_url), Some(sig_url)) = (
            asset(&zip_name),
            asset(SUMS).and_then(https),
            asset(SUMS_SIG).and_then(https),
        ) else {
            continue;
        };
        let Some(zip_url) = https(zip) else {
            continue;
        };
        let zip_size = zip["size"].as_u64().unwrap_or(0);
        found.push((
            v,
            Package {
                tag: tag.to_owned(),
                version,
                zip_name,
                zip_url,
                zip_size,
                sums_url,
                sig_url,
            },
        ));
    }
    found.sort_by(|a, b| b.0.cmp(&a.0));
    Ok(found.into_iter().map(|(_, p)| p).collect())
}

/// The newest release by asset names ([`packages`]), for the selection tests; `latest` checks the signature first.
#[cfg(test)]
fn pick(json: &str, prefix: &str) -> Result<Package> {
    packages(json, prefix)?
        .into_iter()
        .next()
        .ok_or_else(|| E::NoPackage.into())
}

/// The newest [`packages`] release whose signed SHA256SUMS.txt checks with `key`.  A higher release whose signature
/// fails is skipped, so it cannot hide a signed release below it; `get` downloads an asset's text.
pub fn pick_signed(
    json: &str,
    prefix: &str,
    key: &str,
    get: impl Fn(&str) -> Result<String>,
) -> Result<Package> {
    let mut first_err = None;
    for p in packages(json, prefix)? {
        match expected_hash(&p, key, &get) {
            Ok(_) => return Ok(p),
            Err(e) => {
                first_err.get_or_insert(e);
            }
        }
    }
    Err(first_err.unwrap_or_else(|| E::NoPackage.into()))
}

/// The signed-list assets (SHA256SUMS.txt, .minisig) are a few KB.
const ASSET_MAX_BYTES: u64 = 1 << 20;
/// The GitHub release list is about 40 KB a release (11 releases: 414,661 bytes), so 16 MiB leaves room past 30.
const LIST_MAX_BYTES: u64 = 16 << 20;

/// A signed-list asset's text, capped at [`ASSET_MAX_BYTES`].
fn get_asset_text(url: &str) -> Result<String> {
    get_text(url, ASSET_MAX_BYTES)
}

/// Text fetched into memory, refused above `max_bytes` or after 30 seconds instead of buffered whole.
fn get_text(url: &str, max_bytes: u64) -> Result<String> {
    let out = forza::curl::curl()
        .args([
            "-H",
            "Accept: application/vnd.github+json",
            "--max-filesize",
        ])
        .arg(max_bytes.to_string())
        .args(["--max-time", "30", "--url", url])
        .output()
        .map_err(|e| E::Download {
            detail: e.to_string(),
        })?;
    ensure!(
        out.status.success(),
        E::Download {
            detail: String::from_utf8_lossy(&out.stderr).trim().to_owned()
        }
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Ask GitHub which package is the newest and signed by the release key.
pub fn latest(prefix: &str) -> Result<Package> {
    pick_signed(
        &get_text(API, LIST_MAX_BYTES)?,
        prefix,
        forza::release::UPDATE_KEY,
        get_asset_text,
    )
}

pub use forza::apply::sha256_of;

/// The file must hash to `want`; a mismatch deletes it.
pub fn verify(path: &Path, want: &str) -> Result<()> {
    let got = sha256_of(path).map_err(|e| E::Download {
        detail: e.to_string(),
    })?;
    if got != want.to_ascii_lowercase() {
        let _ = std::fs::remove_file(path);
        return Err(E::HashMismatch.into());
    }
    Ok(())
}

/// The package's SHA-256: its line in SHA256SUMS.txt, trusted only once `key` (the release key) checks the signature
/// beside it, for this release's tag.  `get` downloads an asset's text.  Whoever can replace a release's assets could
/// replace both the package and its hash, but not sign the list.
fn expected_hash(p: &Package, key: &str, get: impl Fn(&str) -> Result<String>) -> Result<String> {
    forza::release::signed_sum(
        key,
        &get(&p.sums_url)?,
        &get(&p.sig_url)?,
        &p.zip_name,
        &p.tag,
    )
    .map_err(|detail| E::Download { detail }.into())
}

/// Download the package into the temp folder (an earlier download that still matches is reused) and return its path.
pub fn download(p: &Package, cancel: &AtomicBool, progress: &dyn Fn(u64, u64)) -> Result<PathBuf> {
    let want = expected_hash(p, forza::release::UPDATE_KEY, get_asset_text)?;
    let dir = std::env::temp_dir().join("Forza-WCCF-Installer");
    std::fs::create_dir_all(&dir).map_err(|e| E::Download {
        detail: e.to_string(),
    })?;
    let (file, part) = (
        dir.join(&p.zip_name),
        dir.join(format!("{}.part", p.zip_name)),
    );
    if file.is_file() && verify(&file, &want).is_ok() {
        return Ok(file);
    }
    let mut child = forza::curl::curl()
        .arg("-o")
        .arg(&part)
        .args(["--url", &p.zip_url])
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| E::Download {
            detail: e.to_string(),
        })?;
    while child.try_wait()?.is_none() {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&part);
            return Err(E::Cancelled.into());
        }
        progress(std::fs::metadata(&part).map_or(0, |m| m.len()), p.zip_size);
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        E::Download {
            detail: String::from_utf8_lossy(&out.stderr).trim().to_owned()
        }
    );
    verify(&part, &want)?;
    std::fs::rename(&part, &file).map_err(|e| E::Download {
        detail: e.to_string(),
    })?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rel(tag: &str, draft: bool, pre: bool, at: &str, assets: &[&str]) -> String {
        let a: Vec<String> = assets
            .iter()
            .map(|n| format!(r#"{{"name":"{n}","size":10,"browser_download_url":"https://example.test/{tag}/{n}"}}"#))
            .collect();
        format!(
            r#"{{"tag_name":"{tag}","draft":{draft},"prerelease":{pre},"published_at":"{at}","assets":[{}]}}"#,
            a.join(",")
        )
    }

    fn list(rels: &[String]) -> String {
        format!("[{}]", rels.join(","))
    }

    #[test]
    fn newest_usable_release_wins() {
        let z = |v: &str| format!("Forza-WCCF-2017-18-{v}.zip");
        let all = |v: &str| {
            vec![
                z(v),
                "SHA256SUMS.txt".to_owned(),
                "SHA256SUMS.txt.minisig".to_owned(),
            ]
        };
        let a = |v: &str| {
            all(v)
                .iter()
                .map(String::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let r = |tag: &str, draft, pre, at: &str, v: &str| {
            let a = a(v);
            rel(
                tag,
                draft,
                pre,
                at,
                &a.iter().map(String::as_str).collect::<Vec<_>>(),
            )
        };
        let json = list(&[
            r("v0.1.0", false, false, "2026-10-01T00:00:00Z", "0.1.0"),
            r("v0.3.0", true, false, "2026-10-20T00:00:00Z", "0.3.0"), // draft
            r("v0.2.0", false, true, "2026-10-15T00:00:00Z", "0.2.0"), // pre-release, newest usable
            rel(
                "v0.2.1",
                false,
                false,
                "2026-10-18T00:00:00Z",
                &["Forza-WCCF-2017-18-0.2.1.zip"],
            ), // no checksum
            rel(
                "v0.2.2",
                false,
                false,
                "2026-10-19T00:00:00Z",
                &["Forza-WCCF-2010-11-0.2.2.zip", "SHA256SUMS.txt"],
            ), // other edition
            rel(
                "v0.2.3",
                false,
                false,
                "2026-10-19T00:00:00Z",
                &["Forza-WCCF-2017-18-0.2.3.zip", "SHA256SUMS.txt"],
            ), // no signature (#460: a release from before signed updates, refused at download)
            r("v0.2.4", false, false, "2026-10-19T00:00:00Z", "0.1.0"), // another release's package (#460)
        ]);
        let p = pick(&json, PREFIX_1718).unwrap();
        assert_eq!((p.tag.as_str(), p.version.as_str()), ("v0.2.0", "0.2.0"));
        assert_eq!(
            p.zip_url,
            "https://example.test/v0.2.0/Forza-WCCF-2017-18-0.2.0.zip"
        );
        assert_eq!(
            p.sig_url,
            "https://example.test/v0.2.0/SHA256SUMS.txt.minisig"
        );
        // only a release without its checksum: refused
        let json = list(&[rel(
            "v2",
            false,
            false,
            "2026-10-01T00:00:00Z",
            &["Forza-WCCF-2017-18-2.0.zip"],
        )]);
        assert_eq!(
            pick(&json, PREFIX_1718).unwrap_err().downcast_ref::<E>(),
            Some(&E::NoPackage)
        );
        assert!(pick("{}", PREFIX_1718).is_err());
    }

    /// A test build (a tag with a pre-release part, `v0.4.0-rc.1`) is never a new install's package, however recent;
    /// the newest by version wins, not the last published (#281).
    #[test]
    fn a_test_build_is_never_picked() {
        let r = |tag: &str, at: &str, v: &str| {
            let z = format!("Forza-WCCF-2017-18-{v}.zip");
            rel(
                tag,
                false,
                true,
                at,
                &[&z, "SHA256SUMS.txt", "SHA256SUMS.txt.minisig"],
            )
        };
        let json = list(&[
            r("v0.3.1", "2026-10-10T00:00:00Z", "0.3.1"),
            r("v0.4.0-rc.1", "2026-11-01T00:00:00Z", "0.4.0-rc.1"),
            r("v0.3.0", "2026-10-20T00:00:00Z", "0.3.0"), // an older version published later (a re-upload)
        ]);
        assert_eq!(pick(&json, PREFIX_1718).unwrap().version, "0.3.1");
        let only_test = list(&[r("v0.4.0-rc.1", "2026-11-01T00:00:00Z", "0.4.0-rc.1")]);
        assert_eq!(
            pick(&only_test, PREFIX_1718)
                .unwrap_err()
                .downcast_ref::<E>(),
            Some(&E::NoPackage)
        );
    }

    /// A package is only fetched over TLS: the same release is refused with an `http://` asset URL and kept with an
    /// `https://` one (#358).
    #[test]
    fn a_plain_http_url_is_refused() {
        let z = "Forza-WCCF-2017-18-0.1.0.zip";
        let a = |name: &str, url: &str| {
            format!(r#"{{"name":"{name}","size":10,"browser_download_url":"{url}"}}"#)
        };
        let json = |zip_scheme: &str, sum_scheme: &str, sig_scheme: &str| {
            let zip = a(z, &format!("{zip_scheme}://example.test/v0.1.0/{z}"));
            let sum = a(
                "SHA256SUMS.txt",
                &format!("{sum_scheme}://example.test/v0.1.0/SHA256SUMS.txt"),
            );
            let sig = a(
                "SHA256SUMS.txt.minisig",
                &format!("{sig_scheme}://example.test/v0.1.0/SHA256SUMS.txt.minisig"),
            );
            format!(
                r#"[{{"tag_name":"v0.1.0","draft":false,"prerelease":false,"assets":[{zip},{sum},{sig}]}}]"#
            )
        };
        // the package, its checksum and their signature each refused over plain HTTP
        for (zip, sum, sig) in [
            ("http", "https", "https"),
            ("https", "http", "https"),
            ("https", "https", "http"),
        ] {
            assert_eq!(
                pick(&json(zip, sum, sig), PREFIX_1718)
                    .unwrap_err()
                    .downcast_ref::<E>(),
                Some(&E::NoPackage),
                "{zip} {sum} {sig}"
            );
        }
        assert_eq!(
            pick(&json("https", "https", "https"), PREFIX_1718)
                .unwrap()
                .zip_url,
            format!("https://example.test/v0.1.0/{z}")
        );
    }

    /// A signed 0.8.0 package, and its assets served with `sums` as its SHA256SUMS.txt.
    fn signed(sums: &str) -> (Package, impl Fn(&str) -> Result<String> + use<>) {
        use forza::release::test_signed::SIG;
        let z = "Forza-WCCF-2017-18-0.8.0.zip";
        let json = list(&[rel(
            "v0.8.0",
            false,
            false,
            "2026-12-13T00:00:00Z",
            &[z, "SHA256SUMS.txt", "SHA256SUMS.txt.minisig"],
        )]);
        let sums = sums.to_owned();
        let serve = move |u: &str| match u.rsplit('/').next() {
            Some("SHA256SUMS.txt") => Ok(sums.clone()),
            Some("SHA256SUMS.txt.minisig") => Ok(SIG.to_owned()),
            _ => Err(anyhow::anyhow!("{u}: 404")),
        };
        (pick(&json, PREFIX_1718).unwrap(), serve)
    }

    /// #460: a replaced package with its hash in a replaced SHA256SUMS.txt is refused before anything is downloaded;
    /// the list the release key signed gives the package's hash.
    #[test]
    fn tampered_sums_with_a_valid_package_hash_are_refused() {
        use forza::release::test_signed::{KEY, SUMS};
        let (p, get) = signed(SUMS);
        assert_eq!(expected_hash(&p, KEY, get).unwrap(), "a".repeat(64));
        let theirs = forza::apply::sha256_of(&std::env::current_exe().unwrap()).unwrap();
        let (p, get) = signed(&SUMS.replacen(&"a".repeat(64), &theirs, 1));
        let e = expected_hash(&p, KEY, get).unwrap_err().to_string();
        assert!(e.contains("not the one the release key signed"), "{e}");
        // another release's signed list beside this tag
        let (mut p, get) = signed(SUMS);
        p.tag = "v0.9.0".to_owned();
        let e = expected_hash(&p, KEY, get).unwrap_err().to_string();
        assert!(e.contains("signed for another release"), "{e}");
    }

    #[test]
    fn a_mismatching_download_is_refused_and_deleted() {
        let f = std::env::temp_dir().join(format!("fetch-test-{}.zip", std::process::id()));
        std::fs::write(&f, b"package").unwrap();
        let good = sha256_of(&f).unwrap();
        assert!(verify(&f, &good.to_uppercase()).is_ok());
        let bad = verify(&f, &"0".repeat(64)).unwrap_err();
        assert_eq!(bad.downcast_ref::<E>(), Some(&E::HashMismatch));
        assert!(!f.exists());
    }

    /// REVIEW #5: a bogus higher release (assets present, signature fails) is skipped so the signed release below it
    /// is chosen, not hidden.
    #[test]
    fn a_bogus_higher_release_does_not_hide_the_signed_one() {
        use forza::release::test_signed::{KEY, SIG, SUMS};
        let json = list(&[
            rel(
                "v0.9.0",
                false,
                false,
                "2026-12-10T00:00:00Z",
                &[
                    "Forza-WCCF-2017-18-0.9.0.zip",
                    "SHA256SUMS.txt",
                    "SHA256SUMS.txt.minisig",
                ],
            ),
            rel(
                "v0.8.0",
                false,
                false,
                "2026-12-01T00:00:00Z",
                &[
                    "Forza-WCCF-2017-18-0.8.0.zip",
                    "SHA256SUMS.txt",
                    "SHA256SUMS.txt.minisig",
                ],
            ),
        ]);
        let get = |u: &str| {
            if u.contains("/v0.8.0/") {
                Ok(if u.ends_with(".minisig") {
                    SIG.to_owned()
                } else {
                    SUMS.to_owned()
                })
            } else {
                Err(anyhow::anyhow!("{u}: 404"))
            }
        };
        assert_eq!(
            pick(&json, PREFIX_1718).unwrap().tag,
            "v0.9.0",
            "by names alone"
        );
        let p = pick_signed(&json, PREFIX_1718, KEY, get).unwrap();
        assert_eq!((p.tag.as_str(), p.version.as_str()), ("v0.8.0", "0.8.0"));
        assert_eq!(expected_hash(&p, KEY, get).unwrap(), "a".repeat(64));
        // no signed release at all: the highest candidate's refusal is reported
        let only9 = list(&[rel(
            "v0.9.0",
            false,
            false,
            "2026-12-10T00:00:00Z",
            &[
                "Forza-WCCF-2017-18-0.9.0.zip",
                "SHA256SUMS.txt",
                "SHA256SUMS.txt.minisig",
            ],
        )]);
        let e = pick_signed(&only9, PREFIX_1718, KEY, get).unwrap_err();
        assert!(e.to_string().contains("v0.9.0"), "{e}");
    }

    /// REVIEW #3: a text asset larger than the cap is refused instead of buffered whole.
    #[test]
    fn an_oversized_text_asset_is_refused() {
        let f = std::env::temp_dir().join(format!("fetch-big-{}.txt", std::process::id()));
        std::fs::write(&f, vec![b'a'; (1 << 20) + 1]).unwrap();
        let url = format!("file:///{}", f.display().to_string().replace('\\', "/"));
        let e = get_asset_text(&url).unwrap_err();
        std::fs::remove_file(&f).unwrap();
        assert!(
            matches!(e.downcast_ref::<E>(), Some(E::Download { .. })),
            "{e}"
        );
        let low = e.to_string().to_ascii_lowercase();
        assert!(low.contains("63") || low.contains("maximum"), "{e}");
    }

    /// Regression in #3: a release-list-sized response over 1 MiB is accepted by the list path (16 MiB cap) while
    /// the signed-list asset path still refuses it (1 MiB cap).
    #[test]
    fn a_release_list_over_one_mib_is_accepted_and_an_asset_is_refused() {
        let f = std::env::temp_dir().join(format!("fetch-list-{}.json", std::process::id()));
        std::fs::write(&f, vec![b'a'; 2 << 20]).unwrap();
        let url = format!("file:///{}", f.display().to_string().replace('\\', "/"));
        let list = get_text(&url, LIST_MAX_BYTES);
        let asset = get_asset_text(&url);
        std::fs::remove_file(&f).unwrap();
        assert_eq!(list.unwrap().len(), 2 << 20);
        let e = asset.unwrap_err();
        assert!(
            matches!(e.downcast_ref::<E>(), Some(E::Download { .. })),
            "{e}"
        );
        let low = e.to_string().to_ascii_lowercase();
        assert!(low.contains("63") || low.contains("maximum"), "{e}");
    }
}
