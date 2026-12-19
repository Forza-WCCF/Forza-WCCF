//! UPDATE: the kit's releases and test builds (pre-releases).  The chosen one's kit ZIP is downloaded,
//! unzipped into data\update and copied over the kit folder - data\ (club cards, keys, settings, logs) is never
//! written, and nothing is copied while the game or a kit tool runs.  Files the old kit shipped (files.txt) that the
//! new one does not are removed; then setup runs again, and English if on.
//!
//! The download and the unzip are Windows' own curl.exe and tar.exe (in System32 since Windows 10 1803): HTTPS with
//! Windows' certificates, and tar refuses a ZIP entry that would land outside its folder (an absolute path or "..").

use std::ffi::OsStr;
use std::io::{self, Read};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;
use std::{env, fs, thread};

use forza::apply::{Failed, LEGACY, manifest, obsolete};
use forza::release::{SUMS, SUMS_SIG};
use launcher::Kit;
use launcher::release::{curl, no_target, system32, update_url};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::text::{t, tf};
use crate::{log, plain_error, say};

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    pub tag: String,
    pub test: bool,
    pub date: String,
    pub page: String,
    /// The release notes carry the marker `needs-installer`: the game data changed, UPDATE copies nothing.
    pub needs_installer: bool,
    /// The release notes (markdown, remote text: shown only through `launcher::release::notes`).
    pub notes: String,
    zip_name: String,
    zip_url: String,
    zip_size: u64,
    /// The release's SHA256SUMS.txt and its signature (SHA256SUMS.txt.minisig, none before 0.8): [`expected_hash`].
    sums_url: Option<String>,
    sig_url: Option<String>,
}

/// The releases that have this edition's ZIP, `Forza-WCCF-<edition>-<version>.zip` (the tag without its `v`), in the order
/// the target lists them (GitHub's shape).  The installer's ZIP and the other edition's are never taken.
fn releases(json: &str, edition: &str) -> Result<Vec<Release>, String> {
    let list: Vec<Value> = serde_json::from_str(json).map_err(|e| format!("not a list of releases ({e})"))?;
    Ok(list
        .iter()
        .filter(|r| r["draft"].as_bool() != Some(true))
        .filter_map(|r| {
            let tag = r["tag_name"].as_str()?;
            launcher::release::parse(tag)?;
            let name = format!("Forza-WCCF-{edition}-{}.zip", tag.strip_prefix('v').unwrap_or(tag));
            let assets = r["assets"].as_array()?;
            let find = |n: &str| assets.iter().find(|a| a["name"].as_str() == Some(n));
            let asset = find(&name)?;
            let https = |a: &Value| {
                a["browser_download_url"]
                    .as_str()
                    .filter(|u| u.starts_with("https://"))
                    .map(str::to_owned)
            };
            Some(Release {
                tag: tag.to_owned(),
                test: launcher::release::is_test(tag),
                date: r["published_at"].as_str().unwrap_or("").chars().take(10).collect(),
                page: r["html_url"].as_str().unwrap_or("").to_owned(),
                needs_installer: r["body"]
                    .as_str()
                    .is_some_and(|b| b.to_ascii_lowercase().contains("needs-installer")),
                notes: r["body"].as_str().unwrap_or("").to_owned(),
                zip_url: https(asset)?,
                zip_size: asset["size"].as_u64().unwrap_or(0),
                sums_url: find(SUMS).and_then(https),
                sig_url: find(SUMS_SIG).and_then(https),
                zip_name: name,
            })
        })
        .collect())
}

/// The SHA-256 the download must have: the ZIP's line in the release's SHA256SUMS.txt, trusted only once `key` (the
/// release key) checks the signature beside it.  `get` downloads an asset's text.  A release from before signed updates
/// (0.7.x) is listed but refused here: whoever can replace a release's assets could replace both a ZIP and its hash.
fn expected_hash(r: &Release, key: &str, get: impl Fn(&str) -> Result<String, String>) -> Result<String, String> {
    let (Some(sums), Some(sig)) = (&r.sums_url, &r.sig_url) else {
        return Err(format!(
            "{} has no signed {SUMS} (a release from before signed updates)",
            r.tag
        ));
    };
    forza::release::signed_sum(key, &get(sums)?, &get(sig)?, &r.zip_name, &r.tag)
}

/// The file's SHA-256 is `expected`, hashed as it is read.
pub(crate) fn verify(file: &Path, expected: &str) -> Result<(), String> {
    let mut f = fs::File::open(file).map_err(|e| format!("{}: {e}", file.display()))?;
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(format!("{}: {e}", file.display())),
        }
    }
    let got: String = hash.finalize().iter().map(|b| format!("{b:02x}")).collect();
    if got == expected {
        Ok(())
    } else {
        Err(format!("sha256 {got}, expected {expected}"))
    }
}

/// The release to announce: the highest version newer than `installed` (a test build only to a test build of its
/// series: `launcher::release::is_newer`), the same rule as UPDATE's "(newer)"; the list's order does not count.  A
/// release UPDATE would refuse (no signed SHA256SUMS.txt, [`expected_hash`]) is not announced, so it cannot hide a signed
/// one; a `needs-installer` release is, UPDATE sends the player to the installer.  [`checked`] has checked the
/// signature of both before the list gets here.
pub fn newest<'a>(list: &'a [Release], installed: &str) -> Option<&'a Release> {
    list.iter()
        .filter(|r| r.needs_installer || (r.sums_url.is_some() && r.sig_url.is_some()))
        .filter(|r| launcher::release::is_newer(&r.tag, installed))
        .max_by_key(|r| launcher::release::parse(&r.tag))
}

/// The list to offer: a `needs-installer` release (UPDATE opens its page) and the release to announce ([`newest`]) only
/// when `key` checks their signed SHA256SUMS.txt for their tag ([`expected_hash`]); one that fails is dropped, with the
/// reason in the log, and the next newest is checked.  Whoever can put up releases without the release key cannot have
/// a release announced, chosen first or its page opened by UPDATE.  Two small downloads (`get`) per checked release.
pub fn checked(
    mut list: Vec<Release>,
    installed: &str,
    key: &str,
    get: impl Fn(&str) -> Result<String, String>,
) -> Vec<Release> {
    let signed = |r: &Release| match expected_hash(r, key, &get) {
        Ok(_) => true,
        Err(e) => {
            log(&format!("update: {} not offered: {e}", r.tag));
            false
        }
    };
    list.retain(|r| !r.needs_installer || signed(r));
    while let Some(i) = newest(&list, installed).and_then(|n| list.iter().position(|r| r.tag == n.tag)) {
        if list[i].needs_installer || signed(&list[i]) {
            break;
        }
        list.remove(i);
    }
    list
}

/// An asset's text (curl.exe).  SHA256SUMS.txt and its signature are a few KB: a larger asset (attacker-controlled)
/// or a transfer over 30 seconds is refused instead of buffered into memory whole.
pub fn get(url: &str) -> Result<String, String> {
    let args = ["--max-filesize", "1048576", "--max-time", "30", "--url", url];
    let out = curl().args(args).output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("{url}: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The row UPDATE chooses first: the announced one (a tester's next cut), else the installed build, else the first
/// release that is not a test build, else 0.
pub fn preselect(list: &[Release], installed: &str) -> usize {
    let at = |r: Option<&Release>| r.and_then(|r| list.iter().position(|x| x.tag == r.tag));
    let here = launcher::release::parse(installed);
    at(newest(list, installed))
        .or_else(|| {
            list.iter()
                .position(|r| here.is_some() && launcher::release::parse(&r.tag) == here)
        })
        .or_else(|| list.iter().position(|r| !r.test))
        .unwrap_or(0)
}

/// The row to choose in a fresh `list`: the release the player picked in the `old` one (`selected`, a row other than
/// its [`preselect`]) when it is still listed, else [`preselect`].
pub fn reselect(old: &[Release], selected: Option<usize>, list: &[Release], installed: &str) -> usize {
    selected
        .filter(|&i| i != preselect(old, installed))
        .and_then(|i| old.get(i))
        .and_then(|picked| list.iter().position(|r| r.tag == picked.tag))
        .unwrap_or_else(|| preselect(list, installed))
}

pub fn fetch(edition: &str) -> Result<Vec<Release>, String> {
    if no_target() {
        return Ok(Vec::new());
    }
    let api = format!("{}releases?per_page=30", update_url()?);
    let out = curl()
        .args(["-H", "Accept: application/vnd.github+json", "--url", &api])
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    releases(&String::from_utf8_lossy(&out.stdout), edition)
}

fn running_check(kit: &Kit) -> Result<(), String> {
    match launcher::procs::running_from(kit.dir()) {
        Some(p) => Err(close_game(&p)),
        None => Ok(()),
    }
}

fn close_game(p: &Path) -> String {
    let name = p.file_name().map_or(p.as_os_str(), OsStr::new).display().to_string();
    tf("launcher.msg_close_game", &[("name", &name)])
}

/// curl.exe fetches `url` into `file` (`resume`: on from the bytes already there, an HTTP Range request), with the
/// progress line "`label`  N / M MB" against `total` bytes every 200 ms. A server or proxy that refuses the Range
/// request gets the whole file once instead: the bytes there are deleted first.
pub(crate) fn download(file: &Path, url: &str, total: u64, label: &str, resume: bool) -> Result<(), String> {
    match curl_into(file, url, total, label, resume) {
        Err((code, _)) if resume && cannot_resume(code) => {
            log(&format!(
                "  {}: the server cannot resume (curl exit 33), from zero",
                file.display()
            ));
            let _ = fs::remove_file(file);
            curl_into(file, url, total, label, false)
        }
        r => r,
    }
    .map_err(|(_, e)| e)
}

/// curl's exit code 33: "HTTP server does not seem to support byte ranges. Cannot resume."
fn cannot_resume(code: Option<i32>) -> bool {
    code == Some(33)
}

/// One curl.exe run of [`download`] -> its exit code with the error.
fn curl_into(file: &Path, url: &str, total: u64, label: &str, resume: bool) -> Result<(), (Option<i32>, String)> {
    let mut cmd = curl();
    if resume {
        cmd.args(["-C", "-"]);
    }
    let mut child = cmd
        .arg("-o")
        .arg(file)
        .args(["--url", url])
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| {
            (
                None,
                tf(
                    "launcher.msg_download_failed",
                    &[("error", &plain_error(&e.to_string()))],
                ),
            )
        })?;
    while child.try_wait().map_err(|e| (None, e.to_string()))?.is_none() {
        let got = fs::metadata(file).map_or(0, |m| m.len());
        let mb = |b: u64| b as f64 / 1_048_576.0;
        say(
            format!("{label}  {:.1} / {:.1} MB", mb(got), mb(total)),
            (got.saturating_mul(900) / total.max(1)).min(900) as u32,
        );
        thread::sleep(Duration::from_millis(200));
    }
    let out = child.wait_with_output().map_err(|e| (None, e.to_string()))?;
    if !out.status.success() {
        let why = plain_error(String::from_utf8_lossy(&out.stderr).trim());
        return Err((
            out.status.code(),
            tf("launcher.msg_download_failed", &[("error", &why)]),
        ));
    }
    Ok(())
}

/// Download, unzip, copy over the kit folder, remove what the new kit no longer ships.
pub fn apply(kit: &Kit, r: &Release) -> Result<(), String> {
    if r.needs_installer {
        return Err(tf("launcher.msg_needs_installer", &[("tag", &r.tag)]));
    }
    running_check(kit)?;
    let dir = kit.dir();
    let work = dir.join("data").join("update");
    let unzipped = work.join("kit");
    let zip = work.join("kit.zip");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&unzipped).map_err(|e| format!("{}: {e}", work.display()))?;

    // the SHA-256 the release key signed for the ZIP, before anything is downloaded
    let expected = match expected_hash(r, forza::release::UPDATE_KEY, get) {
        Ok(h) => h,
        Err(e) => {
            log(&format!("update: {} refused: {e}", r.tag));
            let _ = fs::remove_dir_all(&work);
            return Err(t("launcher.msg_unverified"));
        }
    };

    let label = tf("launcher.msg_downloading", &[("tag", &r.tag)]);
    log(&label);
    download(&zip, &r.zip_url, r.zip_size, &label, false)?;

    if let Err(e) = verify(&zip, &expected) {
        log(&format!("  {e}"));
        let _ = fs::remove_dir_all(&work);
        return Err(t("launcher.msg_unverified"));
    }

    log(&t("launcher.msg_unzipping"));
    say(t("launcher.msg_unzipping"), 920);
    let out = system32("tar.exe")
        .arg("-xf")
        .arg(&zip)
        .arg("-C")
        .arg(&unzipped)
        .output()
        .map_err(|e| {
            log(&format!("  tar: {e}"));
            t("launcher.msg_unzip_failed")
        })?;
    if !out.status.success() {
        log(&format!("  tar: {}", String::from_utf8_lossy(&out.stderr).trim()));
        return Err(t("launcher.msg_unzip_failed"));
    }
    // the ZIP holds one folder (Forza-WCCF-2010-11\, or WCCF-2010-11-kit\ in older releases): whichever holds Launcher.exe
    let top = fs::read_dir(&unzipped)
        .map_err(|e| e.to_string())?
        .flatten()
        .map(|e| e.path())
        .find(|p| p.join("Launcher.exe").is_file())
        .ok_or_else(|| t("launcher.msg_not_a_kit"))?;

    running_check(kit)?; // the game may have started during the download
    log(&tf("launcher.msg_copying", &[("tag", &r.tag)]));
    say(tf("launcher.msg_copying", &[("tag", &r.tag)]), 950);
    // this running Launcher.exe last: `replace_running` swaps it for the new one, which the next start runs.  If the swap
    // fails with no Launcher.exe left, the copy kept beside it goes back
    let me = dir.join("Launcher.exe");
    let kept = dir.join("Launcher.exe.old");
    install(&top, dir, &work, || {
        let failed = |(p, e): (&Path, io::Error)| {
            let name = p.file_name().map_or(p.as_os_str(), OsStr::new).display().to_string();
            tf(
                "launcher.msg_write_failed",
                &[("path", &name), ("error", &e.to_string())],
            )
        };
        swap_self(&me, &kept, || replace_running(&me, &top.join("Launcher.exe"))).map_err(failed)
    })
}

/// The Launcher.exe swap: `me` goes into `kept` first, so it goes back when the swap has already moved it away and then
/// fails (the folder would hold no Launcher.exe at all).  When even that copy fails, both errors are reported and the copy
/// stays: `kept` sits beside `me`, since data\update goes on a rollback.  `kept` is held open without delete sharing
/// until the swap is over: a second Launcher starting in between ([`tidy`] removes `Launcher.exe.old`) cannot take it.
/// An error comes with the file it was on.
fn swap_self<'a>(
    me: &'a Path,
    kept: &'a Path,
    swap: impl FnOnce() -> io::Result<()>,
) -> Result<(), (&'a Path, io::Error)> {
    use std::io::{Seek, SeekFrom};
    use std::os::windows::fs::OpenOptionsExt;
    // `me` first: after a failed put-back it may be gone, and the spare is then the only copy, not to be truncated
    let mut running = fs::File::open(me).map_err(|e| match e.kind() {
        io::ErrorKind::NotFound if kept.is_file() => {
            let left = io::Error::new(e.kind(), format!("{e}; the Launcher left is {}", kept.display()));
            (me, left)
        }
        _ => (me, e),
    })?;
    let mut spare = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .share_mode(1) // FILE_SHARE_READ: no delete, no rename while held
        .open(kept)
        .map_err(|e| (kept, e))?;
    io::copy(&mut running, &mut spare)
        .and_then(|_| spare.sync_all()) // on the disk before Launcher.exe moves: a power loss keeps a whole spare
        .map_err(|e| (kept, e))?;
    drop(running);
    let done = swap().map_err(|e| (me, e));
    if let Err((_, e)) = &done
        && !me.is_file()
    {
        // written beside and flushed, then renamed in: a put-back that fails half way or a power loss right after it
        // leaves no short Launcher.exe (the spare goes next).  A scanner may hold the fresh file for a moment: the
        // rename tries again for up to 1 s
        let restore = me.with_extension("exe.restore");
        let back = spare
            .seek(SeekFrom::Start(0))
            .and_then(|_| {
                let mut to = fs::File::create(&restore)?;
                io::copy(&mut spare, &mut to)?;
                to.sync_all()
            })
            .and_then(|()| forza::cards::swap_in(&restore, me, 50, 20));
        if let Err(back) = back {
            let _ = fs::remove_file(&restore);
            return Err((
                me,
                io::Error::new(e.kind(), format!("{e}; {back} ({})", kept.display())),
            ));
        }
    }
    drop(spare);
    if me.is_file() {
        let _ = fs::remove_file(kept); // the kit folder holds its Launcher.exe: the spare goes
    }
    done
}

/// The running Launcher.exe `me` swapped for the new one `new` (#361).  The copy is written beside it and flushed first.
/// Windows refuses to replace a running exe's last name, so the running one first gets a second name,
/// `.Launcher.<pid>.__relocated__.exe` (a hard link); then one rename puts the copy in place of Launcher.exe.  A kill or
/// a power loss at any point leaves a whole Launcher.exe, old or new, and [`finish_swap`] completes an old one at the
/// next start.  [`tidy`] removes the second name once the old one has exited.  A scanner holding the fresh copy gets
/// the rename tried again for up to 1 s.
fn replace_running(me: &Path, new: &Path) -> io::Result<()> {
    replace_until(me, new, None, &mut || true)
}

/// [`replace_running`], the copy checked against the SHA-256 `want` before it goes in, asking `go` before each step: a
/// test stops there as a kill would, with nothing undone.
fn replace_until(me: &Path, new: &Path, want: Option<&str>, go: &mut dyn FnMut() -> bool) -> io::Result<()> {
    let (Some(dir), Some(stem)) = (me.parent(), me.file_stem().and_then(OsStr::to_str)) else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, me.display().to_string()));
    };
    let pid = std::process::id();
    let temp = dir.join(format!(".{stem}.{pid}.__temp__.exe"));
    // the first name free: an earlier swap in this process may have left its old Launcher running from one
    let at = |n: u32| match n {
        0 => dir.join(format!(".{stem}.{pid}.__relocated__.exe")),
        n => dir.join(format!(".{stem}.{pid}.{n}.__relocated__.exe")),
    };
    let away = (0..16)
        .map(at)
        .find(|p| fs::remove_file(p).is_ok() || !p.exists())
        .unwrap_or_else(|| at(16));
    let mut killed = false;
    let mut step = || {
        killed = !go();
        if killed {
            Err(io::Error::other("killed"))
        } else {
            Ok(())
        }
    };
    let mut linked = false;
    let swapped = step()
        .and_then(|()| fs::File::create(&temp))
        .and_then(|mut to| {
            io::copy(&mut fs::File::open(new)?, &mut to)?;
            to.sync_all()
        })
        .and_then(|()| match want {
            Some(w) if forza::apply::sha256_of(&temp)? != w => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} is not the Launcher.exe files.sha256 lists", new.display()),
            )),
            _ => Ok(()),
        })
        .and_then(|()| step())
        .and_then(|()| {
            // a read-only Launcher.exe cannot be renamed over; its second name shares the attribute
            let mut rw = fs::metadata(me)?.permissions();
            if rw.readonly() {
                #[allow(
                    clippy::permissions_set_readonly_false,
                    reason = "Windows: clears FILE_ATTRIBUTE_READONLY"
                )]
                rw.set_readonly(false);
                fs::set_permissions(me, rw)?;
            }
            // shortcut: a folder with no hard links (FAT32, exFAT) keeps the two renames and their gap; the spare
            // Launcher.exe.old and the troubleshooting line cover it
            linked = fs::hard_link(me, &away).is_ok();
            step()
        })
        .and_then(|()| {
            let mut tries = 20;
            loop {
                let Err(e) = (if linked {
                    fs::rename(&temp, me)
                } else {
                    two_renames(me, &temp, &away)
                }) else {
                    return Ok(());
                };
                tries -= 1;
                let busy = e.kind() == io::ErrorKind::PermissionDenied || matches!(e.raw_os_error(), Some(32 | 33));
                if !busy || tries == 0 || !me.is_file() {
                    return Err(e);
                }
                thread::sleep(Duration::from_millis(50));
            }
        });
    if swapped.is_err() && !killed {
        let _ = fs::remove_file(&temp);
        if linked {
            let _ = fs::remove_file(&away);
        }
    }
    swapped
}

/// `me` renamed to `away` and `temp` to `me`; when the second fails the first is undone at once.  An error with no
/// `me` left is `swap_self`'s to put the spare back.
fn two_renames(me: &Path, temp: &Path, away: &Path) -> io::Result<()> {
    fs::rename(me, away)?;
    let Err(e) = fs::rename(temp, me) else {
        return Ok(());
    };
    let _ = fs::rename(away, me);
    Err(e)
}

/// The unzipped kit `top` over the kit folder `dir`, `replace` (the Launcher.exe swap) last; `work` (data\update) goes
/// when done.  Nothing is touched unless every listed file is there and whole; a failure on the way puts the old kit back.
fn install(top: &Path, dir: &Path, work: &Path, replace: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let write_failed = |p: &Path, e: io::Error| {
        tf(
            "launcher.msg_write_failed",
            &[("path", &p.display().to_string()), ("error", &e.to_string())],
        )
    };
    // data\ is the player's; Launcher.exe is swapped in by `replace` (`replace_running`)
    let skip = ["data", "Launcher.exe"];
    forza::apply::apply(top, dir, work, &skip, write_failed, replace, &|l| log(l)).map_err(|f| match f {
        Failed::Running(p) => close_game(&p),
        Failed::Damaged(bad) => tf("launcher.msg_update_files_missing", &[("files", &bad.join(", "))]),
        Failed::RolledBack(e) => tf("launcher.msg_update_rolled_back", &[("error", &e)]),
        Failed::Stuck(e) => e, // what could not go back is still in data\update\old
    })?;
    let _ = fs::remove_file(dir.join(CUT_OFF)); // every file is in: the cut-off note ends
    Ok(())
}

/// At the start: the Launcher.exe.old an earlier update left, and the launchers an earlier kit had that this one replaced (a kit
/// unzipped by hand over an older one).  Returns the UPDATE note for a copy a crash or power loss cut off ([`cut_off`]).
pub fn tidy(kit: &Kit) -> Option<String> {
    if let Ok(me) = env::current_exe() {
        for l in tidy_beside(&me) {
            log(&format!("update: {l}"));
        }
        // the Launcher an update just replaced may still be closing: its renamed-away copy goes once it has exited
        if let Some(dir) = me.parent().map(Path::to_path_buf)
            && sweep_replaced(&dir, &me)
        {
            thread::spawn(move || {
                for _ in 0..30 {
                    thread::sleep(Duration::from_secs(1));
                    if !sweep_replaced(&dir, &me) {
                        return;
                    }
                }
                log(&format!(
                    "update: a replaced Launcher in {} is still in use, left for the next start",
                    dir.display()
                ));
            });
        }
    }
    if let Some(shipped) = manifest(&kit.dir().join("files.txt")) {
        let legacy: Vec<String> = LEGACY.iter().map(|&f| f.to_owned()).collect();
        for f in obsolete(&legacy, &shipped) {
            let _ = fs::remove_file(kit.dir().join(f));
        }
    }
    cut_off(kit.dir())
}

/// A copy over the kit folder `dir` that a crash or power loss cut off (#460): data\update\old still holds files the
/// copy moved aside, and kit files are not the ones files.sha256 lists (a rollback or a finished update removes
/// data\update).  The UPDATE note that says so, and the files in the log; None while another program from the kit
/// folder runs (its update may still be copying).
fn cut_off(dir: &Path) -> Option<String> {
    let marker = dir.join(CUT_OFF);
    let old = dir.join(r"data\update\old").is_dir();
    if !(old || marker.is_file()) || forza::procs::running_from(dir).is_some() {
        return None;
    }
    if marker.is_file() {
        log("update: a copy was cut off and no update has finished since");
        return Some(t("launcher.msg_update_cut_off"));
    }
    let found = cut_found(dir);
    if found.is_some() {
        let _ = fs::write(&marker, b"");
    }
    found
}

/// [`cut_off`]'s look at the kit files, with data\update\old there.
fn cut_found(dir: &Path) -> Option<String> {
    // the copy moves files.sha256 aside before it writes the new one: none, or an empty one, is a cut too
    let list = fs::read_to_string(dir.join("files.sha256")).unwrap_or_default();
    let listed = listed(&list);
    if listed.is_empty() {
        log("update: a copy was cut off: files.sha256 is missing or empty");
        return Some(t("launcher.msg_update_cut_off"));
    }
    if !whole(&listed) {
        log("update: a copy was cut off: files.sha256 has no version.txt line");
        return Some(t("launcher.msg_update_cut_off"));
    }
    let off = off_list(dir, &listed);
    let first = off.first()?;
    log(&format!(
        "update: a copy was cut off: {} kit files are not the listed ones ({first}, ...)",
        off.len()
    ));
    Some(t("launcher.msg_update_cut_off"))
}

/// Written when [`cut_off`] finds a cut, removed when a whole kit is in place ([`install`], [`finish_swap`], the
/// installer's unpack): a retry removes data\update (and the `old` folder that shows the cut) before it can fail, and
/// the note must outlive that.
const CUT_OFF: &str = r"data\update-cut-off";

/// Whether `listed` is a whole files.sha256: `cargo xtask package` always lists version.txt, so a list without it was
/// cut off while it was being written (a truncated list's first line can be Launcher.exe, which `off_list` skips).
fn whole(listed: &[(String, &str)]) -> bool {
    listed.iter().any(|(_, f)| f.eq_ignore_ascii_case("version.txt"))
}

/// files.sha256's lines: (lower-case hash, path).
fn listed(list: &str) -> Vec<(String, &str)> {
    list.trim_start_matches('\u{feff}')
        .lines()
        .filter_map(|l| l.trim().split_once("  ").map(|(h, f)| (h.to_ascii_lowercase(), f)))
        .collect()
}

/// The files `listed` names in `dir` that are not as listed; Launcher.exe (the swap's) and data\ (the player's, an
/// update leaves it) aside.
fn off_list<'a>(dir: &Path, listed: &[(String, &'a str)]) -> Vec<&'a str> {
    let data = |f: &str| f.split('\\').next().is_some_and(|c| c.eq_ignore_ascii_case("data"));
    listed
        .iter()
        .filter(|(h, f)| {
            !f.eq_ignore_ascii_case("Launcher.exe")
                && !data(f)
                && forza::apply::sha256_of(&dir.join(f)).ok().as_ref() != Some(h)
        })
        .map(|(_, f)| *f)
        .collect()
}

/// The swap's leftovers, the `Launcher.exe.old` beside `me`, the running Launcher.exe, and the
/// `Launcher.exe.restore` a killed put-back left; then [`finish_swap`].  Returns the lines for the log: why
/// `Launcher.exe.old` could not go, and a swap finished or not.  While a swap holds the spare nothing more is done.
fn tidy_beside(me: &Path) -> Vec<String> {
    if let Some(dir) = me.parent() {
        sweep_replaced(dir, me);
    }
    let mut old = me.as_os_str().to_owned();
    old.push(".old");
    let old = Path::new(&old);
    let mut lines = Vec::new();
    match fs::remove_file(old) {
        // held without delete sharing (a sharing violation): a swap runs in another Launcher ([`swap_self`]), and its
        // put-back may be writing the restore copy
        Err(e) if old.is_file() && matches!(e.raw_os_error(), Some(32 | 33)) => return lines,
        r => {
            let _ = fs::remove_file(me.with_extension("exe.restore"));
            if let Some(e) = r.err().filter(|e| e.kind() != io::ErrorKind::NotFound) {
                lines.push(format!("cannot remove {}: {e}", old.display()));
            }
        }
    }
    match finish_swap(me) {
        Some(Ok(())) => lines.push(format!("{} put in, the swap a stopped update left", me.display())),
        Some(Err(e)) => lines.push(format!("cannot finish the swap a stopped update left: {e}")),
        None => {}
    }
    lines
}

/// The Launcher.exe swap an update killed before it (the PC went off, the process was ended) left undone: the kit
/// folder's files.sha256 already lists another Launcher.exe than `me`, the copy data\update\kit holds is that one, and
/// every other file listed is in the kit folder as listed.  It goes in as an update swaps it, with the spare
/// Launcher.exe.old, and data\update goes; the running old one carries on until the next start (#361).  None: nothing
/// to do, or another program from the kit folder runs (its update may still be copying).  An error: a kit folder the
/// copy left half way, with the old Launcher.exe kept.
fn finish_swap(me: &Path) -> Option<io::Result<()>> {
    let dir = me.parent()?;
    if !me.file_name()?.eq_ignore_ascii_case("Launcher.exe") {
        return None; // a renamed copy is not the kit's Launcher
    }
    let list = fs::read_to_string(dir.join("files.sha256")).ok()?;
    let listed = listed(&list);
    if !whole(&listed) {
        return None; // cut off while files.sha256 was written: `cut_off` reports it
    }
    let launcher = |f: &str| f.eq_ignore_ascii_case("Launcher.exe");
    let want = &listed.iter().find(|(_, f)| launcher(f))?.0;
    let work = dir.join("data").join("update");
    let staged = fs::read_dir(work.join("kit"))
        .ok()?
        .flatten()
        .map(|e| e.path().join("Launcher.exe"))
        .find(|p| p.is_file())?;
    let sha = |p: &Path| forza::apply::sha256_of(p).ok();
    if sha(me)? == *want || sha(&staged)? != *want || forza::procs::running_from(dir).is_some() {
        return None;
    }
    // a kill during the copy leaves the new files.sha256 over a half-copied kit: the new Launcher goes only onto the
    // whole new kit
    let off = off_list(dir, &listed);
    if let Some(first) = off.first() {
        let e = format!(
            "{} kit files are not the listed ones ({first}, ...): the old Launcher.exe stays",
            off.len()
        );
        return Some(Err(io::Error::other(e)));
    }
    let done = swap_self(me, &me.with_extension("exe.old"), || {
        replace_until(me, &staged, Some(want.as_str()), &mut || true)
    })
    .map_err(|(_, e)| e);
    if done.is_ok() {
        let _ = fs::remove_dir_all(&work);
        let _ = fs::remove_file(dir.join(CUT_OFF)); // the kit is whole: the cut-off note ends
    }
    Some(done)
}

/// What a swap leaves next to Launcher.exe: `.Launcher.<pid>.__relocated__.exe`, the old Launcher.exe itself, and
/// `.__temp__.exe`, a new one a killed swap left ([`replace_running`]) once it is a minute old (a younger one may be
/// a swap in another Launcher, still writing it); and from earlier kits, which swapped with the
/// self-replace crate, `.Launcher.<random>.__selfdelete__.exe`, its helper that deleted the old Launcher.exe once it had
/// exited (Windows did not always let it delete itself: 33 MB a time piled up).  One still running is locked: its delete
/// fails, it stays and the result is true.
fn sweep_replaced(dir: &Path, me: &Path) -> bool {
    let Some(stem) = me.file_stem().and_then(OsStr::to_str) else {
        return false;
    };
    let mut stayed = false;
    let prefix = format!(".{}.", stem.to_ascii_lowercase());
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        let left = [".__selfdelete__.exe", ".__relocated__.exe", ".__temp__.exe"]
            .iter()
            .any(|s| name.ends_with(s));
        let live = name.ends_with(".__temp__.exe")
            && !entry
                .metadata()
                .and_then(|m| m.modified())
                .is_ok_and(|t| t.elapsed().is_ok_and(|age| age >= Duration::from_secs(60)))
            // a second name of Launcher.exe itself: a swap is between its link and its rename (hard links share the
            // file's times, so no age tells a live one)
            || name.ends_with(".__relocated__.exe") && same_file::is_same_file(entry.path(), me).unwrap_or(false);
        if name.starts_with(&prefix) && left && !live && entry.path() != me {
            stayed |= fs::remove_file(entry.path()).is_err();
        }
    }
    stayed
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn a_refused_resume_starts_over_and_other_failures_keep_the_part() {
        assert!(cannot_resume(Some(33)));
        // a cut connection (56), a timeout (28), an HTTP error (22) or no curl at all keeps the bytes for the next try
        for code in [Some(56), Some(28), Some(22), None] {
            assert!(!cannot_resume(code), "{code:?}");
        }
    }

    /// Modelled on the real v0.3.0 release list.
    const LIST: &str = r#"[
        {"tag_name": "v0.5.0", "prerelease": true, "draft": false, "published_at": "2026-11-01T10:00:00Z",
         "html_url": "https://github.com/x/releases/tag/v0.5.0", "body": "New game data.\n<!-- Needs-Installer -->",
         "assets": [{"name": "Forza-WCCF-2017-18-0.5.0.zip", "browser_download_url": "https://a/z5", "size": 9}]},
        {"tag_name": "v0.4.0-rc.1", "prerelease": true, "draft": false, "published_at": "2026-10-30T10:00:00Z",
         "html_url": "", "body": "",
         "assets": [{"name": "Forza-WCCF-2017-18-0.4.0-rc.1.zip", "browser_download_url": "https://a/rc"}]},
        {"tag_name": "v0.4.0", "draft": true,
         "assets": [{"name": "Forza-WCCF-2017-18-0.4.0.zip", "browser_download_url": "https://a/d"}]},
        {"tag_name": "v0.3.1", "prerelease": true, "published_at": "2026-10-25T10:00:00Z", "html_url": "",
         "assets": [{"name": "Forza-WCCF-2010-11-0.3.1.zip", "browser_download_url": "https://a/old"}]},
        {"tag_name": "v0.3.0", "prerelease": true, "draft": false, "published_at": "2026-10-23T15:18:17Z",
         "html_url": "https://github.com/x/releases/tag/v0.3.0", "body": "Fixes.",
         "assets": [{"name": "Forza-WCCF-Installer-0.3.0-windows-x64.zip", "browser_download_url": "https://a/inst"},
                    {"name": "SHA256SUMS.txt", "browser_download_url": "https://a/sums"},
                    {"name": "Forza-WCCF-2017-18-0.3.0.zip", "browser_download_url": "https://a/z3", "size": 7,
                     "digest": "sha256:ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789ABCDEF0123456789"}]},
        {"tag_name": "v0.2.2", "assets": [{"name": "Forza-WCCF-2017-18-0.2.2.zip", "browser_download_url": "http://a/h"}]}
    ]"#;

    fn tags(list: &[Release]) -> Vec<&str> {
        list.iter().map(|r| r.tag.as_str()).collect()
    }

    #[test]
    fn edition_filter_takes_only_the_editions_zip() {
        let list = releases(LIST, "2017-18").unwrap();
        assert_eq!(tags(&list), ["v0.5.0", "v0.4.0-rc.1", "v0.3.0"]); // no draft, no 2010-11 release, no plain http
        let v3 = list.last().unwrap();
        assert_eq!(
            (v3.zip_url.as_str(), v3.zip_size, v3.date.as_str()),
            ("https://a/z3", 7, "2026-10-23")
        );
        assert_ne!(v3.zip_url, "https://a/inst"); // never the installer's ZIP
        assert_eq!(v3.sums_url.as_deref(), Some("https://a/sums"));
        let old = releases(LIST, "2010-11").unwrap();
        assert_eq!(tags(&old), ["v0.3.1"]);
        assert!(releases(r#"{"message": "API rate limit exceeded"}"#, "2017-18").is_err());
    }

    #[test]
    fn test_builds_and_installer_marker() {
        let list = releases(LIST, "2017-18").unwrap();
        // the prerelease flag is on every alpha release: only the tag's -rc part makes a test build
        assert_eq!(list.iter().map(|r| r.test).collect::<Vec<_>>(), [false, true, false]);
        assert_eq!(
            list.iter().map(|r| r.needs_installer).collect::<Vec<_>>(),
            [true, false, false]
        );
    }

    /// A signed 0.8.0 release, and its assets served with `sums` as its SHA256SUMS.txt.
    fn signed(sums: &str) -> (Release, impl Fn(&str) -> Result<String, String> + use<>) {
        use forza::release::test_signed::SIG;
        let json = r#"[{"tag_name": "v0.8.0", "assets": [
            {"name": "Forza-WCCF-2017-18-0.8.0.zip", "browser_download_url": "https://a/z8"},
            {"name": "SHA256SUMS.txt", "browser_download_url": "https://a/sums"},
            {"name": "SHA256SUMS.txt.minisig", "browser_download_url": "https://a/sig"}]}]"#;
        let sums = sums.to_owned();
        let serve = move |u: &str| match u {
            "https://a/sums" => Ok(sums.clone()),
            "https://a/sig" => Ok(SIG.to_owned()),
            _ => Err(format!("{u}: 404")),
        };
        (releases(json, "2017-18").unwrap().remove(0), serve)
    }

    #[test]
    fn the_hash_comes_from_the_signed_list() {
        let (r, get) = signed(forza::release::test_signed::SUMS);
        assert_eq!(
            expected_hash(&r, forza::release::test_signed::KEY, get),
            Ok("a".repeat(64))
        );
    }

    /// #460: whoever can replace a release's assets swaps in their ZIP and its hash in SHA256SUMS.txt; the release key's
    /// signature no longer fits, and nothing is downloaded.
    #[test]
    fn tampered_sums_with_a_valid_package_hash_are_refused() {
        let theirs = Sha256::digest(b"another Launcher.exe in a ZIP");
        let theirs: String = theirs.iter().map(|b| format!("{b:02x}")).collect();
        let sums = forza::release::test_signed::SUMS.replacen(&"a".repeat(64), &theirs, 1);
        let (r, get) = signed(&sums);
        let e = expected_hash(&r, forza::release::test_signed::KEY, get).unwrap_err();
        assert!(e.contains("not the one the release key signed"), "{e}");
        // the release key of a build is not the test key: the test list is refused there too
        let (r, get) = signed(forza::release::test_signed::SUMS);
        assert!(expected_hash(&r, forza::release::UPDATE_KEY, get).is_err());
    }

    /// #460: an older release's signed list and ZIP put up under a higher tag: the signed comment names the old tag.
    #[test]
    fn another_releases_signed_list_is_refused() {
        let (mut r, _) = signed(forza::release::test_signed::SUMS);
        let serve = |u: &str| match u {
            "https://a/sums" => Ok(forza::release::test_signed::SUMS.to_owned()),
            _ => Ok(forza::release::test_signed::SIG_V079.to_owned()),
        };
        let e = expected_hash(&r, forza::release::test_signed::KEY, serve).unwrap_err();
        assert!(e.contains("signed for another release"), "{e}");
        r.tag = "v0.7.9".to_owned();
        assert_eq!(
            expected_hash(&r, forza::release::test_signed::KEY, serve),
            Ok("a".repeat(64))
        );
    }

    /// A release from before signed updates (0.7.x) is still listed, and refused with the reason for the log.
    #[test]
    fn an_unsigned_release_is_listed_but_refused() {
        let v3 = releases(LIST, "2017-18").unwrap().remove(2);
        assert_eq!(v3.tag, "v0.3.0");
        let e = expected_hash(&v3, forza::release::test_signed::KEY, |u| Ok(u.to_owned())).unwrap_err();
        assert_eq!(
            e,
            "v0.3.0 has no signed SHA256SUMS.txt (a release from before signed updates)"
        );
    }

    #[test]
    fn a_wrong_hash_is_refused() {
        let file = env::temp_dir().join(format!("wccf-verify-test-{}", std::process::id()));
        fs::write(&file, "abc").unwrap();
        let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert!(verify(&file, abc).is_ok());
        assert!(verify(&file, &"0".repeat(64)).is_err());
        fs::remove_file(&file).unwrap();
    }

    #[test]
    fn newest_is_the_first_newer_release_not_a_test_build() {
        let list = releases(LIST, "2017-18").unwrap(); // v0.5.0, v0.4.0-rc.1, v0.3.0
        assert_eq!(newest(&list, "kit-0.3.0").map(|r| r.tag.as_str()), Some("v0.5.0"));
        assert!(newest(&list, "kit-0.5.0").is_none()); // up to date: no notice
        assert!(newest(&list[1..], "kit-0.3.0").is_none()); // only a test build is newer
        assert!(newest(&[], "kit-0.3.0").is_none());
    }

    #[test]
    fn a_test_build_is_told_of_the_next_cut_of_its_series() {
        let r = tagged;
        let list = [r("v0.9.0-cat.10"), r("v0.9.0-cat.2"), r("v0.9.0-rc.5"), r("v0.7.4")];
        let tag = |installed| newest(&list, installed).map(|r| r.tag.as_str());
        assert_eq!(tag("kit-0.7.4"), None); // a release kit: never a test build
        assert_eq!(tag("kit-0.7.3"), Some("v0.7.4"));
        assert_eq!(tag("kit-0.9.0-cat.1"), Some("v0.9.0-cat.10"));
        assert_eq!(tag("kit-0.9.0-cat.10"), None); // up to date
        assert_eq!(tag("kit-0.9.0-rc.6"), None); // another series
        assert_eq!(
            newest(&[r("v0.9.0"), r("v0.9.0-cat.3")], "kit-0.9.0-cat.2").map(|r| r.tag.as_str()),
            Some("v0.9.0")
        );
    }

    fn tagged(tag: &str) -> Release {
        let json = format!(
            r#"[{{"tag_name": "{tag}", "assets": [{{"name": "Forza-WCCF-2017-18-{}.zip", "browser_download_url": "https://a/z"}},
                {{"name": "SHA256SUMS.txt", "browser_download_url": "https://a/s"}},
                {{"name": "SHA256SUMS.txt.minisig", "browser_download_url": "https://a/m"}}]}}]"#,
            &tag[1..]
        );
        releases(&json, "2017-18").unwrap().remove(0)
    }

    /// #460: a newer release without a signed SHA256SUMS.txt (broken, or put there without the release key) is neither
    /// announced nor chosen first; the signed one below it is.
    #[test]
    fn an_unsigned_newer_release_does_not_hide_the_signed_one() {
        let mut unsigned = tagged("v1.0.2");
        unsigned.sig_url = None;
        let list = [unsigned, tagged("v1.0.1")];
        assert_eq!(newest(&list, "kit-1.0.0").map(|r| r.tag.as_str()), Some("v1.0.1"));
        assert_eq!(preselect(&list, "kit-1.0.0"), 1);
    }

    /// #460: a release put up without the release key is not offered: `needs-installer` (UPDATE would open its page,
    /// with whatever installer the release holds) or another release's signed list copied beside its ZIP.  A signed
    /// `needs-installer` release stays and is announced.
    #[test]
    fn a_release_the_key_did_not_sign_is_not_offered() {
        use forza::release::test_signed::{KEY, SIG, SUMS};
        let signed = r#"{"name": "SHA256SUMS.txt", "browser_download_url": "https://a/sums"},
            {"name": "SHA256SUMS.txt.minisig", "browser_download_url": "https://a/sig"}"#;
        let json = format!(
            r#"[{{"tag_name": "v0.9.0", "body": "<!-- needs-installer -->", "assets": [
                {{"name": "Forza-WCCF-2017-18-0.9.0.zip", "browser_download_url": "https://a/z9"}}]}},
            {{"tag_name": "v0.8.5", "assets": [
                {{"name": "Forza-WCCF-2017-18-0.8.5.zip", "browser_download_url": "https://a/z85"}}, {signed}]}},
            {{"tag_name": "v0.8.0", "body": "<!-- needs-installer -->", "assets": [
                {{"name": "Forza-WCCF-2017-18-0.8.0.zip", "browser_download_url": "https://a/z8"}}, {signed}]}},
            {{"tag_name": "v0.6.0", "body": "needs-installer", "assets": [
                {{"name": "Forza-WCCF-2017-18-0.6.0.zip", "browser_download_url": "https://a/z6"}}]}},
            {{"tag_name": "v0.5.0", "assets": [
                {{"name": "Forza-WCCF-2017-18-0.5.0.zip", "browser_download_url": "https://a/z5"}}]}}]"#
        );
        let serve = |u: &str| match u {
            "https://a/sums" => Ok(SUMS.to_owned()),
            "https://a/sig" => Ok(SIG.to_owned()),
            _ => Err(format!("{u}: 404")),
        };
        let list = checked(releases(&json, "2017-18").unwrap(), "kit-0.7.0", KEY, serve);
        // v0.5.0 (unsigned, older, no marker) stays listed: UPDATE refuses it with its reason
        assert_eq!(tags(&list), ["v0.8.0", "v0.5.0"]);
        let newest = newest(&list, "kit-0.7.0").unwrap();
        assert_eq!((newest.tag.as_str(), newest.needs_installer), ("v0.8.0", true));
    }

    #[test]
    fn newest_is_the_highest_version_whatever_the_order() {
        let tag = |list: &[Release], installed| newest(list, installed).map(|r| r.tag.clone());
        let out_of_order = [tagged("v0.9.0-cat.2"), tagged("v0.9.0-cat.10")];
        assert_eq!(tag(&out_of_order, "kit-0.9.0-cat.1").as_deref(), Some("v0.9.0-cat.10"));
        let release_last = [tagged("v0.9.0-cat.3"), tagged("v0.9.0")];
        assert_eq!(tag(&release_last, "kit-0.9.0-cat.2").as_deref(), Some("v0.9.0"));
    }

    #[test]
    fn update_chooses_the_next_cut_the_installed_build_or_the_newest_release() {
        let list = [tagged("v0.9.0-cat.3"), tagged("v0.9.0-cat.2"), tagged("v0.7.4")];
        assert_eq!(preselect(&list, "kit-0.9.0-cat.1"), 0); // cat.3
        assert_eq!(preselect(&list, "kit-0.9.0-cat.3"), 0); // itself, not a downgrade to v0.7.4
        assert_eq!(preselect(&list, "kit-0.7.3"), 2); // v0.7.4
        assert_eq!(preselect(&list, "unknown"), 2);
        assert_eq!(preselect(&[], "kit-0.7.3"), 0);
    }

    #[test]
    fn a_refreshed_list_keeps_the_release_the_player_picked() {
        // a release kit picked v0.7.3 (row 1) and confirmed v0.7.4 (row 0); then a test build is published on top
        let old = [tagged("v0.7.4"), tagged("v0.7.3")];
        let new = [tagged("v0.9.0-cat.1"), tagged("v0.7.4"), tagged("v0.7.3")];
        assert_eq!(reselect(&old, Some(1), &new, "kit-0.7.2"), 2); // still v0.7.3, not row 1 (v0.7.4)
        assert_eq!(reselect(&old, Some(0), &new, "kit-0.7.2"), 1); // the preselection moves with the list
        assert_eq!(reselect(&old, None, &new, "kit-0.7.2"), 1);
        assert_eq!(reselect(&old, Some(1), &new[..2], "kit-0.7.2"), 1); // the pick is gone: preselect
        // the confirm names a tag: "Install v0.7.4?" finds v0.7.4 in the new list, where row 0 is the test build
        let confirmed = &old[0].tag;
        assert_eq!(
            new.iter().find(|r| &r.tag == confirmed).map(|r| r.tag.as_str()),
            Some("v0.7.4")
        );
        assert!(new[0].test);
    }

    #[test]
    fn invalid_target_finds_no_update() {
        assert!(launcher::release::invalid("https://updates.invalid/wccf/"));
        assert!(!launcher::release::invalid(launcher::release::UPDATE_URL));
    }

    /// REVIEW #3: a SHA256SUMS.txt or .minisig larger than the text cap is refused, not buffered whole.
    #[test]
    fn an_oversized_asset_text_is_refused() {
        let t = crate::scratch();
        let big = t.path().join("SHA256SUMS.txt");
        fs::write(&big, vec![b'a'; (1 << 20) + 1]).unwrap();
        let url = format!("file:///{}", big.display().to_string().replace('\\', "/"));
        let e = get(&url).unwrap_err();
        let low = e.to_ascii_lowercase();
        assert!(low.contains("63") || low.contains("maximum"), "{e}");
    }

    /// A kit folder `kit` with a.dll "old" and files.txt, and an unzipped kit `top` with a.dll, bin\\b.exe "new" and its lists.
    fn kits(name: &str) -> (PathBuf, PathBuf, PathBuf, PathBuf) {
        let base = env::temp_dir().join(format!("wccf-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let (kit, work) = (base.join("kit"), base.join("kit").join("data").join("update"));
        let top = work.join("kit").join("Forza-WCCF-2017-18");
        fs::create_dir_all(top.join("bin")).unwrap();
        fs::write(kit.join("a.dll"), "old").unwrap();
        fs::write(kit.join("files.txt"), "a.dll\r\nfiles.txt\r\n").unwrap();
        fs::write(top.join("a.dll"), "new").unwrap();
        fs::write(top.join("bin").join("b.exe"), "new").unwrap();
        fs::write(
            top.join("files.txt"),
            "\u{feff}a.dll\r\nbin\\b.exe\r\nfiles.sha256\r\nfiles.txt\r\n",
        )
        .unwrap();
        let new: String = Sha256::digest(b"new").iter().map(|b| format!("{b:02x}")).collect();
        fs::write(
            top.join("files.sha256"),
            format!("{new}  a.dll\r\n{new}  bin\\b.exe\r\n"),
        )
        .unwrap();
        (base, kit, work, top)
    }

    fn old_kit_unchanged(kit: &Path) {
        assert_eq!(fs::read_to_string(kit.join("a.dll")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(kit.join("files.txt")).unwrap(),
            "a.dll\r\nfiles.txt\r\n"
        );
        assert!(!kit.join("bin").join("b.exe").exists());
    }

    #[test]
    fn a_missing_or_changed_file_refuses_the_update() {
        let (base, kit, work, top) = kits("missing");
        fs::remove_file(top.join("bin").join("b.exe")).unwrap(); // the antivirus took it
        fs::write(top.join("a.dll"), "eaten").unwrap();
        let e = install(&top, &kit, &work, || Ok(())).unwrap_err();
        assert!(e.contains("a.dll") && e.contains("bin\\b.exe"), "{e}");
        old_kit_unchanged(&kit);
        assert!(!work.exists());
        // files.sha256 without a line for a file files.txt lists: that file is not checked, so it is refused
        let (base3, _, _, top3) = kits("unhashed");
        let new: String = Sha256::digest(b"new").iter().map(|b| format!("{b:02x}")).collect();
        fs::write(top3.join("files.sha256"), format!("{new}  a.dll\r\n")).unwrap();
        assert_eq!(forza::apply::damaged(&top3), ["bin\\b.exe"]);
        fs::remove_dir_all(&base3).unwrap();
        // an older kit, files.txt only: a file it lists that is not there is enough
        let (base2, kit2, work2, top2) = kits("missing-old");
        fs::remove_file(top2.join("files.sha256")).unwrap();
        fs::remove_file(top2.join("bin").join("b.exe")).unwrap();
        assert_eq!(forza::apply::damaged(&top2), ["bin\\b.exe", "files.sha256"]);
        assert!(install(&top2, &kit2, &work2, || Ok(())).is_err());
        old_kit_unchanged(&kit2);
        fs::remove_dir_all(&base).unwrap();
        fs::remove_dir_all(&base2).unwrap();
    }

    #[test]
    fn a_failure_on_the_way_puts_the_old_kit_back() {
        let (base, kit, work, top) = kits("rollback");
        // the Launcher.exe swap fails after every file was copied
        let e = install(&top, &kit, &work, || Err("locked".into())).unwrap_err();
        assert!(e.contains("locked"), "{e}");
        old_kit_unchanged(&kit);
        assert!(!work.exists());
        // a copy that fails half way: a folder where bin\\b.exe must go (a.dll is already written)
        let (base2, kit2, work2, top2) = kits("rollback-mid");
        fs::create_dir_all(kit2.join("bin").join("b.exe")).unwrap();
        assert!(install(&top2, &kit2, &work2, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(kit2.join("a.dll")).unwrap(), "old");
        assert_eq!(
            fs::read_to_string(kit2.join("files.txt")).unwrap(),
            "a.dll\r\nfiles.txt\r\n"
        );
        fs::remove_dir_all(&base).unwrap();
        fs::remove_dir_all(&base2).unwrap();
    }

    #[test]
    fn a_whole_kit_is_installed() {
        let (base, kit, work, top) = kits("whole");
        fs::create_dir_all(kit.join("data")).unwrap();
        fs::write(kit.join(CUT_OFF), b"").unwrap();
        install(&top, &kit, &work, || Ok(())).unwrap();
        assert!(!kit.join(CUT_OFF).exists(), "a finished update ends the cut-off note");
        assert_eq!(fs::read_to_string(kit.join("a.dll")).unwrap(), "new");
        assert_eq!(fs::read_to_string(kit.join("bin").join("b.exe")).unwrap(), "new");
        assert!(
            fs::read_to_string(kit.join("files.txt"))
                .unwrap()
                .contains("files.sha256")
        );
        assert!(!work.exists());
        fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn self_replace_leftovers_go_a_locked_one_stays() {
        let dir = env::temp_dir().join(format!("wccf-sweep-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let me = dir.join("Launcher.exe");
        let names = [
            ".Launcher.abc.__selfdelete__.exe",
            ".Launcher.def.__relocated__.exe",
            ".Launcher.ghi.__selfdelete__.exe",
            ".Other.abc.__selfdelete__.exe",
            "Launcher.exe",
        ];
        for n in names {
            fs::write(dir.join(n), "x").unwrap();
        }
        #[cfg(windows)]
        let _lock = {
            use std::os::windows::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .read(true)
                .share_mode(1) // FILE_SHARE_READ only: no delete while open, as a running helper
                .open(dir.join(names[2]))
                .unwrap()
        };
        assert_eq!(sweep_replaced(&dir, &me), cfg!(windows), "a locked one stayed");
        let left = |n: &str| dir.join(n).exists();
        assert!(!left(names[0]) && !left(names[1]));
        assert_eq!(left(names[2]), cfg!(windows));
        assert!(left(names[3]) && left(names[4]));
        #[cfg(windows)]
        drop(_lock);
        assert!(
            !sweep_replaced(&dir, &me),
            "it goes once unlocked: the start's retry ends"
        );
        assert!(!left(names[2]));
        fs::remove_dir_all(&dir).unwrap();
    }

    /// A swap that has moved the running Launcher.exe aside and then fails puts the kept copy back.
    #[test]
    fn a_failed_swap_puts_the_launcher_back() {
        let t = crate::scratch();
        let (me, kept) = (
            t.path().join("Launcher.exe"),
            t.path().join("data").join("update").join("Launcher.exe"),
        );
        fs::create_dir_all(kept.parent().unwrap()).unwrap();
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&kept, b"last update's copy").unwrap();
        let e = swap_self(&me, &kept, || {
            fs::remove_file(&me)?; // the swap renames it away first
            Err(io::Error::other("the kit folder is locked"))
        })
        .unwrap_err();
        assert_eq!(
            (e.0, e.1.to_string().as_str()),
            (me.as_path(), "the kit folder is locked")
        );
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
    }

    /// When the kept copy cannot go back either, both errors are reported and the copy stays: it is then the only
    /// Launcher.exe left.
    #[test]
    fn a_failed_swap_that_cannot_go_back_reports_both_and_keeps_the_copy() {
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        fs::write(&me, b"the running launcher").unwrap();
        let e = swap_self(&me, &kept, || {
            fs::remove_file(&me)?; // the swap renames it away first
            fs::create_dir(&me)?; // and it will not take the copy back
            Err(io::Error::other("the kit folder is locked"))
        })
        .unwrap_err();
        let e = e.1.to_string();
        assert!(
            e.contains("the kit folder is locked") && e.contains("Launcher.exe.old"),
            "{e}"
        );
        assert_eq!(fs::read(&kept).unwrap(), b"the running launcher");
        // the update is still offered: a second try must not empty the only copy left
        swap_self(&me, &kept, || Err(io::Error::other("the kit folder is locked"))).unwrap_err();
        assert_eq!(fs::read(&kept).unwrap(), b"the running launcher");
        assert!(!t.path().join("Launcher.exe.restore").exists());
    }

    /// A spare that cannot be written is named, not Launcher.exe (#361); the swap is not tried.
    #[test]
    fn a_spare_that_cannot_be_written_is_the_file_named() {
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        fs::write(&me, b"the running launcher").unwrap();
        fs::create_dir(&kept).unwrap(); // it will not open as a file
        let e = swap_self(&me, &kept, || panic!("no swap without a spare")).unwrap_err();
        assert_eq!(e.0, kept);
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
    }

    /// A try after a put-back that failed finds no Launcher.exe: the error names the spare, the only copy left (#361).
    #[test]
    fn a_retry_with_no_launcher_names_the_spare_left() {
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        fs::write(&kept, b"the only copy").unwrap();
        let e = swap_self(&me, &kept, || panic!("no swap without a Launcher.exe")).unwrap_err();
        assert_eq!(e.0, me);
        assert!(e.1.to_string().contains(&kept.display().to_string()), "{}", e.1);
        assert_eq!(fs::read(&kept).unwrap(), b"the only copy");
    }

    /// A scanner holding the fresh restore copy for a moment (no delete sharing) does not fail the put-back (#361).
    #[test]
    fn a_put_back_waits_for_a_scanner_on_the_fresh_file() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        let restore = t.path().join("Launcher.exe.restore");
        fs::write(&me, b"the running launcher").unwrap();
        let scanner = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE: the copy is written, the rename waits
            .open(&restore)
            .unwrap();
        let done = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            drop(scanner);
        });
        let e = swap_self(&me, &kept, || {
            fs::remove_file(&me)?; // the swap renames it away first
            Err(io::Error::other("the kit folder is locked"))
        })
        .unwrap_err();
        done.join().unwrap();
        assert_eq!(
            e.1.to_string(),
            "the kit folder is locked",
            "the put-back itself worked"
        );
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(!restore.exists() && !kept.exists());
    }

    /// The start removes a `Launcher.exe.restore` a killed put-back left, but not while another Launcher's swap holds
    /// the spare: its put-back may be writing that file (#361).
    #[test]
    fn the_start_removes_a_stray_restore_unless_a_swap_runs() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        let restore = t.path().join("Launcher.exe.restore");
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&restore, b"half a launcher").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(1) // as swap_self holds it
            .open(&kept)
            .unwrap();
        assert!(tidy_beside(&me).is_empty(), "a held spare is not a failure");
        assert!(restore.exists() && kept.exists(), "a swap runs: both stay");
        drop(held);
        assert!(tidy_beside(&me).is_empty());
        assert!(!restore.exists() && !kept.exists());
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
    }

    /// A `Launcher.exe.old` that can never go (here a folder; a read-only file or an ACL alike) is no swap: the stray
    /// restore copy still goes, and the failure is returned for the log (#361).
    #[test]
    fn a_spare_that_cannot_go_does_not_keep_a_stray_restore() {
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        let restore = t.path().join("Launcher.exe.restore");
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&restore, b"half a launcher").unwrap();
        fs::create_dir(&kept).unwrap();
        let e = tidy_beside(&me).join("; ");
        assert!(e.contains("Launcher.exe.old"), "{e}");
        assert!(!restore.exists());
    }

    /// A second Launcher started between the copy and the swap runs its start's tidy: the kept copy must survive it,
    /// or a swap that then fails leaves the kit folder with no Launcher.exe (#361).
    #[test]
    fn a_second_launcher_starting_during_the_swap_leaves_the_kept_copy() {
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        fs::write(&me, b"the running launcher").unwrap();
        swap_self(&me, &kept, || {
            tidy_beside(&me); // the second Launcher's start
            fs::remove_file(&me)?; // the swap renames it away first
            Err(io::Error::other("the kit folder is locked"))
        })
        .unwrap_err();
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(!kept.exists());
    }

    /// A swap that works leaves the new Launcher.exe and no spare; a `Launcher.exe.old` left anyway (the Launcher was
    /// killed during the swap) goes at the next start.
    #[test]
    fn a_swap_replaces_the_launcher_and_the_next_start_removes_the_spare() {
        let t = crate::scratch();
        let (me, kept) = (t.path().join("Launcher.exe"), t.path().join("Launcher.exe.old"));
        fs::write(&me, b"the running launcher").unwrap();
        swap_self(&me, &kept, || {
            fs::rename(&me, t.path().join(".Launcher.abc.__relocated__.exe"))?;
            fs::write(&me, b"the new launcher")
        })
        .unwrap();
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        assert!(!kept.exists());
        fs::write(&kept, b"a spare").unwrap();
        tidy_beside(&me);
        assert!(!kept.exists());
        assert!(!t.path().join(".Launcher.abc.__relocated__.exe").exists());
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
    }

    /// The swap puts the new Launcher.exe in place and the running one aside under a name the next start's tidy
    /// removes; no copy is left half way and the spare goes (#361).
    #[test]
    fn the_swap_renames_the_new_launcher_in_and_the_next_start_removes_the_old() {
        let t = crate::scratch();
        let (me, kept, new) = (
            t.path().join("Launcher.exe"),
            t.path().join("Launcher.exe.old"),
            t.path().join("unzipped.exe"),
        );
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        swap_self(&me, &kept, || replace_running(&me, &new)).unwrap();
        let away = left_by_swap(t.path(), "__relocated__.exe");
        let temp = left_by_swap(t.path(), "__temp__.exe");
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        assert_eq!(fs::read(&away).unwrap(), b"the running launcher");
        assert!(!temp.exists() && !kept.exists());
        assert!(tidy_beside(&me).is_empty());
        assert!(!away.exists());
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
    }

    /// A rename that fails (a scanner holds the fresh copy past the retries) leaves the running Launcher.exe in place
    /// and drops its second name: no put-back from the spare is needed.  The copy was whole before the rename (#361).
    #[test]
    fn a_failing_rename_leaves_the_old_launcher_in_place() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = crate::scratch();
        let (me, kept, new) = (
            t.path().join("Launcher.exe"),
            t.path().join("Launcher.exe.old"),
            t.path().join("unzipped.exe"),
        );
        let temp = left_by_swap(t.path(), "__temp__.exe");
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        let mut scanner = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(3) // FILE_SHARE_READ | FILE_SHARE_WRITE: the copy is written, no rename while held
            .open(&temp)
            .unwrap();
        let e = swap_self(&me, &kept, || replace_running(&me, &new)).unwrap_err();
        assert_eq!(
            (e.0, e.1.raw_os_error()),
            (me.as_path(), Some(32)),
            "a sharing violation"
        );
        let mut seen = Vec::new();
        scanner.read_to_end(&mut seen).unwrap();
        assert_eq!(seen, b"the new launcher", "written and whole before the swap");
        drop(scanner);
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(!kept.exists());
        let away = left_by_swap(t.path(), "__relocated__.exe");
        assert!(!away.exists());
        tidy_beside(&me);
        assert!(temp.exists(), "a fresh temp may be another swap's: it stays");
        age(&temp);
        tidy_beside(&me); // the temp the held delete left goes at a start a minute later
        assert!(!temp.exists());
    }

    /// A scanner holding the fresh copy for a moment does not fail the swap, and while the pair is tried again the
    /// folder keeps its Launcher.exe (#361).
    #[test]
    fn a_scanner_on_the_fresh_copy_keeps_launcher_exe_in_place_between_tries() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = crate::scratch();
        let (me, new) = (t.path().join("Launcher.exe"), t.path().join("unzipped.exe"));
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        let scanner = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .share_mode(3) // no delete sharing: the renames wait
            .open(left_by_swap(t.path(), "__temp__.exe"))
            .unwrap();
        let swap = {
            let (me, new) = (me.clone(), new.clone());
            thread::spawn(move || replace_running(&me, &new))
        };
        thread::sleep(Duration::from_millis(300)); // a few tries in
        // three looks: one may fall into the two renames of a try, not all three
        let present = (0..3).any(|_| {
            thread::sleep(Duration::from_millis(7));
            me.is_file()
        });
        drop(scanner);
        swap.join().unwrap().unwrap();
        assert!(present, "no Launcher.exe while the swap waited on the scanner");
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        assert!(!left_by_swap(t.path(), "__temp__.exe").exists());
    }

    /// The start's sweep leaves a `.__temp__.exe` under a minute old (another Launcher's swap may be writing it) and
    /// removes an older one a killed swap left (#361).
    #[test]
    fn the_sweep_leaves_a_fresh_temp_and_removes_an_old_one() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        let temp = t.path().join(".Launcher.7.__temp__.exe");
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&temp, b"half a launcher").unwrap();
        assert!(!sweep_replaced(t.path(), &me), "a fresh one is skipped, not stuck");
        assert!(temp.exists());
        age(&temp);
        sweep_replaced(t.path(), &me);
        assert!(!temp.exists() && me.exists());
    }

    /// The start's sweep leaves a second name of Launcher.exe itself (another Launcher's swap is between its link and its
    /// rename) and removes it once it is another file than Launcher.exe (#361).
    #[test]
    fn the_sweep_leaves_a_live_swaps_second_name() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        let away = t.path().join(".Launcher.7.__relocated__.exe");
        fs::write(&me, b"the running launcher").unwrap();
        fs::hard_link(&me, &away).unwrap();
        sweep_replaced(t.path(), &me);
        assert!(away.exists(), "a live swap's second name stays");
        fs::remove_file(&me).unwrap();
        fs::write(&me, b"the new launcher").unwrap(); // the swap's rename
        sweep_replaced(t.path(), &me);
        assert!(!away.exists());
    }

    /// A Launcher.exe that cannot be replaced (held with no delete sharing) stays as it was, with no temp copy and no
    /// second name left.
    #[test]
    fn a_launcher_that_cannot_move_away_stays_and_the_copy_goes() {
        use std::os::windows::fs::OpenOptionsExt;
        let t = crate::scratch();
        let (me, new) = (t.path().join("Launcher.exe"), t.path().join("unzipped.exe"));
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        let held = fs::OpenOptions::new().read(true).share_mode(1).open(&me).unwrap();
        let e = replace_running(&me, &new).unwrap_err();
        drop(held);
        assert!(matches!(e.raw_os_error(), Some(5 | 32)), "the replace was refused: {e}");
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(!left_by_swap(t.path(), "__temp__.exe").exists());
        assert!(!left_by_swap(t.path(), "__relocated__.exe").exists());
        let names: Vec<_> = fs::read_dir(t.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        assert_eq!(names.len(), 2, "{names:?}");
    }

    /// A new Launcher missing from the unzipped kit fails before Launcher.exe is touched and leaves no temp copy.
    #[test]
    fn a_missing_new_launcher_fails_before_the_running_one_moves() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        fs::write(&me, b"the running launcher").unwrap();
        let e = replace_running(&me, &t.path().join("unzipped.exe")).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::NotFound);
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(!left_by_swap(t.path(), "__temp__.exe").exists());
        assert!(!left_by_swap(t.path(), "__relocated__.exe").exists());
    }

    /// A Launcher killed during its update's swap leaves the old Launcher.exe in a kit folder whose files.sha256 already
    /// lists the new one: the next start swaps in the checked copy data\update\kit still holds, and only that (#361).
    #[test]
    fn the_next_start_finishes_a_swap_a_kill_left_undone() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        let staged = t.path().join(r"data\update\kit\Forza-WCCF-2017-18\Launcher.exe");
        let list = t.path().join("files.sha256");
        let version = b"kit-0.8.0";
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::write(t.path().join("version.txt"), version).unwrap();
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&staged, b"half a new launcher").unwrap();
        let sum = |b: &[u8]| Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect::<String>();
        let listed = format!(
            "\u{feff}{}  Launcher.exe\r\n{}  version.txt\r\n",
            sum(b"the new launcher"),
            sum(version)
        );
        fs::write(&list, &listed).unwrap();
        tidy_beside(&me);
        assert_eq!(
            fs::read(&me).unwrap(),
            b"the running launcher",
            "a copy that is not the listed one stays out"
        );
        fs::write(&staged, b"the new launcher").unwrap();
        tidy_beside(&me);
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        // a kit folder whose list still names the running Launcher (killed before files.sha256 was copied) keeps it
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(
            &list,
            format!(
                "{}  launcher.exe\r\n{}  version.txt\r\n",
                sum(b"the running launcher"),
                sum(version)
            ),
        )
        .unwrap();
        tidy_beside(&me);
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
    }

    /// REVIEW #2: a swap finished at the start ends the cut-off note: the kit is whole again.
    #[test]
    fn a_finished_swap_clears_the_cut_off_note() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        let version = b"kit-0.8.0";
        fs::write(t.path().join("version.txt"), version).unwrap();
        stage(t.path(), b"the running launcher", b"the new launcher");
        fs::write(
            t.path().join("files.sha256"),
            format!(
                "{}  Launcher.exe\r\n{}  version.txt\r\n",
                sum(b"the new launcher"),
                sum(version)
            ),
        )
        .unwrap();
        fs::create_dir_all(t.path().join(r"data\update\old")).unwrap();
        fs::write(t.path().join(CUT_OFF), b"").unwrap();
        tidy_beside(&me);
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        assert!(
            !t.path().join(CUT_OFF).exists(),
            "the kit is whole: the cut-off note ends"
        );
    }

    /// A running Launcher.exe (here a copy of this test program mapped as an exe image, as Windows holds a running
    /// program's file) cannot have its name replaced, only renamed away; with its second name it can (#361).
    #[test]
    fn a_running_launcher_is_replaced_in_one_rename() {
        let t = crate::scratch();
        let (me, new) = (t.path().join("Launcher.exe"), t.path().join("unzipped.exe"));
        fs::copy(env::current_exe().unwrap(), &me).unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        let running = as_running(&me);
        let e = fs::rename(&new, &me).unwrap_err();
        assert_eq!(
            e.kind(),
            io::ErrorKind::PermissionDenied,
            "Windows keeps a running exe's name"
        );
        let (mut steps, mut both) = (0, false);
        replace_until(&me, &new, None, &mut || {
            steps += 1;
            // before the rename: Launcher.exe and its second name, the same running file
            both |= steps == 3 && fs::read(&me).ok() == fs::read(left_by_swap(t.path(), "__relocated__.exe")).ok();
            true
        })
        .unwrap();
        assert!(both, "the second name is there before the one rename");
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        let away = left_by_swap(t.path(), "__relocated__.exe");
        assert!(away.is_file(), "the running one keeps its second name");
        drop(running);
        sweep_replaced(t.path(), &me);
        assert!(!away.exists(), "and the start after it has exited removes it");
    }

    /// A kill before each step of the swap (the copy, the second name, the rename) leaves a whole Launcher.exe, the
    /// old one, and the next start, run by that old one, finishes the swap; with no kill the new one is in (#361).
    #[test]
    fn a_kill_between_any_two_swap_steps_leaves_a_launcher_the_next_start_finishes() {
        for at in 0..=3 {
            let t = crate::scratch();
            let me = t.path().join("Launcher.exe");
            let new = t.path().join(r"data\update\kit\Forza-WCCF-2017-18\Launcher.exe");
            fs::create_dir_all(new.parent().unwrap()).unwrap();
            fs::copy(env::current_exe().unwrap(), &me).unwrap();
            let old = fs::read(&me).unwrap();
            fs::write(&new, b"the new launcher").unwrap();
            // the kit's files are in: its files.sha256 lists the new Launcher.exe
            let version = b"kit-0.8.0";
            fs::write(t.path().join("version.txt"), version).unwrap();
            let listed = format!(
                "{}  Launcher.exe\r\n{}  version.txt\r\n",
                forza::apply::sha256_of(&new).unwrap(),
                sum(version)
            );
            fs::write(t.path().join("files.sha256"), listed).unwrap();
            let running = as_running(&me);
            let mut steps = 0;
            let r = replace_until(&me, &new, None, &mut || {
                steps += 1;
                steps <= at
            });
            assert_eq!(r.is_ok(), at == 3, "{at}: {r:?}");
            if at == 2 {
                let away = left_by_swap(t.path(), "__relocated__.exe");
                assert!(
                    fs::read(&away).is_ok_and(|b| b == old),
                    "the second name, beside Launcher.exe"
                );
            }
            assert_eq!(
                fs::read(&me).unwrap() == old,
                at < 3,
                "{at}: a whole Launcher.exe, the old one until the rename"
            );
            drop(running); // the Launcher killed
            let next = (at < 3).then(|| as_running(&me)); // the old one starts again
            let lines = tidy_beside(&me);
            assert_eq!(fs::read(&me).unwrap(), b"the new launcher", "{at}: {lines:?}");
            drop(next);
        }
    }

    /// A kill during the copy leaves the new files.sha256 over a half-copied kit: the next start leaves the old
    /// Launcher.exe and says why, and swaps only once the kit folder is the listed one; data\update then goes (#361).
    #[test]
    fn a_kill_during_the_copy_leaves_the_old_launcher_on_a_half_copied_kit() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        let script = t.path().join(r"scripts\run.cmd");
        let staged = stage(t.path(), b"the running launcher", b"the new launcher");
        fs::write(&script, b"the old script").unwrap();
        fs::write(t.path().join("version.txt"), b"kit-0.8.0").unwrap();
        let listed = format!(
            "{}  Launcher.exe\r\n{}  scripts\\run.cmd\r\n{}  version.txt\r\n",
            sum(b"the new launcher"),
            sum(b"the new script"),
            sum(b"kit-0.8.0")
        );
        fs::write(t.path().join("files.sha256"), listed).unwrap();
        let lines = tidy_beside(&me).join("; ");
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(lines.contains(r"scripts\run.cmd"), "{lines}");
        fs::write(&script, b"the new script").unwrap();
        // a renamed copy of the Launcher is not the kit's Launcher.exe: it stays as it is
        let copy = t.path().join("Launcher - Copy.exe");
        fs::write(&copy, b"the running launcher").unwrap();
        tidy_beside(&copy);
        assert_eq!(fs::read(&copy).unwrap(), b"the running launcher");
        tidy_beside(&me);
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        assert!(
            !staged.exists() && !t.path().join(r"data\update").exists(),
            "data\\update goes after the swap"
        );
    }

    /// #460: a copy a crash or power loss cut off (data\update\old still there, kit files not the listed ones) is the
    /// UPDATE note that asks for UPDATE again; a whole kit, or one with no copy left over, is not.
    #[test]
    fn a_copy_cut_off_by_a_crash_is_the_update_note() {
        let _globals = crate::text::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::text::set(forza_ui::Lang::En);
        let t = crate::scratch();
        let script = t.path().join(r"scripts\run.cmd");
        stage(t.path(), b"the running launcher", b"the new launcher");
        fs::write(&script, b"the old script").unwrap();
        fs::write(t.path().join("version.txt"), b"kit-0.8.0").unwrap();
        let listed = format!(
            "{}  scripts\\run.cmd\r\n{}  data\\keys.txt\r\n{}  version.txt\r\n",
            sum(b"the new script"),
            sum(b"mine"),
            sum(b"kit-0.8.0")
        );
        fs::write(t.path().join("files.sha256"), listed).unwrap();
        assert_eq!(
            cut_off(t.path()),
            None,
            "no copy left over: an update that stopped before it copied"
        );
        fs::create_dir_all(t.path().join(r"data\update\old")).unwrap();
        assert_eq!(
            cut_off(t.path()).as_deref(),
            Some("The last update stopped before every file was copied. Run UPDATE again.")
        );
        // a retry removes data\update first, then fails before it copies (download, signature, tar): the note stays
        fs::remove_dir_all(t.path().join(r"data\update")).unwrap();
        assert!(cut_off(t.path()).is_some(), "a failed retry");
        // only a finished update ends it (`install`)
        fs::remove_file(t.path().join(CUT_OFF)).unwrap();
        fs::create_dir_all(t.path().join(r"data\update\old")).unwrap();
        fs::write(&script, b"the new script").unwrap();
        assert_eq!(
            cut_off(t.path()),
            None,
            "every file is in: data\\ and Launcher.exe do not count"
        );
        // cut while files.sha256 itself was being replaced: moved aside, the new one not (fully) written
        fs::write(t.path().join("files.sha256"), b"").unwrap();
        assert!(cut_off(t.path()).is_some(), "an empty files.sha256");
        fs::remove_file(t.path().join("files.sha256")).unwrap();
        assert!(cut_off(t.path()).is_some(), "no files.sha256");
    }

    /// REVIEW #1: a files.sha256 cut off after its first line (Launcher.exe) is not a whole list: the start does not
    /// swap the staged Launcher onto a half-copied kit and keeps the cut-off note.
    #[test]
    fn a_files_sha256_cut_off_after_launcher_exe_is_not_a_whole_kit() {
        let _globals = crate::text::TEST_LOCK
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        crate::text::set(forza_ui::Lang::En);
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        stage(t.path(), b"the running launcher", b"the new launcher");
        fs::create_dir_all(t.path().join(r"data\update\old")).unwrap();
        let truncated = format!("{}  Launcher.exe\r\n", sum(b"the new launcher"));
        fs::write(t.path().join("files.sha256"), truncated).unwrap();
        tidy_beside(&me);
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(t.path().join(r"data\update").exists());
        assert_eq!(
            cut_off(t.path()).as_deref(),
            Some("The last update stopped before every file was copied. Run UPDATE again.")
        );
        assert!(t.path().join(CUT_OFF).exists());
    }

    /// While another program from the kit folder runs (its update may still be copying), the start finishes no swap.
    #[test]
    fn no_swap_is_finished_while_a_program_from_the_kit_folder_runs() {
        let t = crate::scratch();
        let me = t.path().join("Launcher.exe");
        stage(t.path(), b"the running launcher", b"the new launcher");
        fs::write(t.path().join("version.txt"), b"kit-0.8.0").unwrap();
        fs::write(
            t.path().join("files.sha256"),
            format!(
                "{}  Launcher.exe\r\n{}  version.txt\r\n",
                sum(b"the new launcher"),
                sum(b"kit-0.8.0")
            ),
        )
        .unwrap();
        let other = t.path().join("other.exe");
        fs::copy(r"C:\Windows\System32\cmd.exe", &other).unwrap();
        let mut run = std::process::Command::new(&other)
            .args(["/d", "/q", "/k"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        tidy_beside(&me);
        let held = fs::read(&me).unwrap();
        run.kill().unwrap();
        run.wait().unwrap();
        assert_eq!(held, b"the running launcher");
        tidy_beside(&me);
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
    }

    /// The old Launcher a swap left running keeps its second name; a second swap in the same session (an update after
    /// the start finished one) takes another name and goes through (#361).
    #[test]
    fn a_second_swap_while_the_first_old_launcher_runs_takes_another_name() {
        let t = crate::scratch();
        let (me, new) = (t.path().join("Launcher.exe"), t.path().join("unzipped.exe"));
        fs::copy(env::current_exe().unwrap(), &me).unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        let running = as_running(&me);
        replace_running(&me, &new).unwrap();
        fs::write(&new, b"a newer launcher").unwrap();
        replace_running(&me, &new).unwrap();
        assert_eq!(fs::read(&me).unwrap(), b"a newer launcher");
        drop(running);
    }

    /// A read-only Launcher.exe is replaced as a writable one is (#361).
    #[test]
    fn a_read_only_launcher_is_replaced() {
        let t = crate::scratch();
        let (me, new) = (t.path().join("Launcher.exe"), t.path().join("unzipped.exe"));
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&new, b"the new launcher").unwrap();
        let mut ro = fs::metadata(&me).unwrap().permissions();
        ro.set_readonly(true);
        fs::set_permissions(&me, ro).unwrap();
        replace_running(&me, &new).unwrap();
        assert_eq!(fs::read(&me).unwrap(), b"the new launcher");
        sweep_replaced(t.path(), &me);
        assert!(!left_by_swap(t.path(), "__relocated__.exe").exists());
    }

    /// A copy that is not the listed Launcher.exe (changed after its check) does not go in, and no temp copy is left.
    #[test]
    fn a_copy_other_than_the_listed_one_stays_out() {
        let t = crate::scratch();
        let (me, new) = (t.path().join("Launcher.exe"), t.path().join("unzipped.exe"));
        fs::write(&me, b"the running launcher").unwrap();
        fs::write(&new, b"another launcher").unwrap();
        let e = replace_until(&me, &new, Some(&sum(b"the new launcher")), &mut || true).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
        assert_eq!(fs::read(&me).unwrap(), b"the running launcher");
        assert!(!left_by_swap(t.path(), "__temp__.exe").exists());
    }

    /// A kit folder `dir` whose Launcher.exe is `old` and whose data\update\kit holds `new`: that copy's path.
    fn stage(dir: &Path, old: &[u8], new: &[u8]) -> PathBuf {
        let staged = dir.join(r"data\update\kit\Forza-WCCF-2017-18\Launcher.exe");
        fs::create_dir_all(staged.parent().unwrap()).unwrap();
        fs::create_dir_all(dir.join("scripts")).unwrap();
        fs::write(dir.join("Launcher.exe"), old).unwrap();
        fs::write(&staged, new).unwrap();
        staged
    }

    /// The bytes' SHA-256 as files.sha256 spells it.
    fn sum(b: &[u8]) -> String {
        Sha256::digest(b).iter().map(|b| format!("{b:02x}")).collect()
    }

    /// `p`, an exe, held as Windows holds a running program's file: mapped as an image.  Closed when dropped.
    fn as_running(p: &Path) -> std::os::windows::io::OwnedHandle {
        use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
        use windows_sys::Win32::System::Memory::{CreateFileMappingW, PAGE_READONLY, SEC_IMAGE};
        let file = fs::File::open(p).unwrap();
        // SAFETY: a valid file handle, no attributes, no name; the section handle is checked before it is owned.
        let section = unsafe {
            CreateFileMappingW(
                file.as_raw_handle(),
                std::ptr::null(),
                PAGE_READONLY | SEC_IMAGE,
                0,
                0,
                std::ptr::null(),
            )
        };
        assert!(!section.is_null(), "{}", io::Error::last_os_error());
        // SAFETY: a fresh handle owned by nothing else.
        unsafe { OwnedHandle::from_raw_handle(section) }
    }

    /// `p` as a file last written two minutes ago.
    fn age(p: &Path) {
        let then = std::time::SystemTime::now() - Duration::from_secs(120);
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(then)
            .unwrap();
    }

    /// The name `replace_running` gives its copies beside Launcher.exe in `dir`.
    fn left_by_swap(dir: &Path, end: &str) -> PathBuf {
        dir.join(format!(".Launcher.{}.{end}", std::process::id()))
    }
}
