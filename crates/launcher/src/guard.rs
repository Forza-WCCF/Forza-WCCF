//! The network guards, checked before any game program starts (2010-11: [`hook_1011`]).  The 2017-18 game calls four
//! IP-helper functions that drop this PC's DHCP lease and change its routes; setup (`scripts\setup.py`) makes copies
//! of client_Release.exe and control_Release.exe that import them from the kit's `wccfnet.dll` (four stubs) instead of
//! IPHLPAPI.DLL, and records the hashes of what it made in `<runtime>\setup-hashes.json`.  A run starts only when every
//! recorded file is still the one setup made, and each guarded program's import table names wccfnet.dll and not
//! IPHLPAPI.DLL.

use std::path::{Path, PathBuf};
use std::{fs, io};

use object::LittleEndian as LE;
use object::pe::ImageNtHeaders32;
use object::read::pe::{Import, PeFile32};
use sha2::{Digest, Sha256};

use crate::run::Text;

/// Setup's record, in the runtime folder (the one above the game folder).
pub const HASHES: &str = "setup-hashes.json";
/// The guard DLL the guarded programs import.
pub const WCCFNET: &str = "wccfnet.dll";
/// The stand-in the game loads by name for its pings (they return at once), in the game folder and seat 1.
pub const ICMP: &str = "ICMP.DLL";
/// The DLL setup's copy of the match engine imports (the same math on every CPU); seat 1 links to the game's.
pub const DMATH: &str = "dmath.dll";
/// The calls wccfnet.dll stubs.
pub const BLOCKED: [&str; 4] = [
    "IpReleaseAddress",
    "IpRenewAddress",
    "CreateIpForwardEntry",
    "SetIpForwardEntry",
];

/// The files the guard checks, each with where setup-hashes.json keeps its hash: the game's two guarded programs, seat
/// 1's own guarded client, wccfnet.dll, the ICMP.DLL stand-in, the match engine and dmath.dll (seat 1's copies of the
/// last four are links to the game's).
pub fn files(game: &Path, seat: &Path, [client, control, engine]: [&str; 3]) -> Vec<(PathBuf, Vec<String>)> {
    let key = |k: &[&str]| k.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
    vec![
        (game.join(client), key(&[client, "guarded"])),
        (game.join(control), key(&[control, "guarded"])),
        (seat.join(client), key(&[&format!("seat1/{client}")])),
        (game.join(WCCFNET), key(&[WCCFNET])),
        (seat.join(WCCFNET), key(&[WCCFNET])),
        (game.join(ICMP), key(&[ICMP])),
        (seat.join(ICMP), key(&[ICMP])),
        (game.join(engine), key(&[engine, "guarded"])),
        (seat.join(engine), key(&[engine, "guarded"])),
        (game.join(DMATH), key(&[DMATH])),
        (seat.join(DMATH), key(&[DMATH])),
    ]
}

/// The whole check for a game folder and its seat 1 (`client`, `control`, `engine`: the programs' names - the game's,
/// or a test's stand-ins): Ok, or what is wrong.
pub fn check(game: &Path, seat: &Path, client: &str, control: &str, engine: &str) -> Result<(), Text> {
    let runtime = game.parent().unwrap_or(game);
    hashes(&runtime.join(HASHES), &files(game, seat, [client, control, engine]))?;
    for exe in [game.join(client), game.join(control), seat.join(client)] {
        imports(&read(&exe)?).map_err(|why| in_file(&exe, why))?;
    }
    Ok(())
}

fn unreadable(path: &Path, e: &io::Error) -> Text {
    Text::key("setup.err_file").arg("path", path.display()).arg("error", e)
}

fn read(path: &Path) -> Result<Vec<u8>, Text> {
    fs::read(path).map_err(|e| unreadable(path, &e))
}

fn in_file(path: &Path, why: Text) -> Text {
    Text::key("text.fail_in_file")
        .arg("file", path.display())
        .part("detail", why)
}

/// Every file's SHA-256 is the one `record` (setup-hashes.json) holds for it.
pub fn hashes(record: &Path, files: &[(PathBuf, Vec<String>)]) -> Result<(), Text> {
    let text = fs::read_to_string(record).map_err(|e| unreadable(record, &e))?;
    let json: serde_json::Value = serde_json::from_str(&text).map_err(|e| {
        Text::key("setup.guard_record_bad")
            .arg("path", record.display())
            .arg("error", e)
    })?;
    for (path, key) in files {
        let want = key
            .iter()
            .try_fold(&json, |v, k| v.get(k))
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| {
                Text::key("setup.guard_no_entry")
                    .arg("path", record.display())
                    .arg("name", key.join(" "))
            })?;
        let data = read(path)?;
        let got: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
        if !got.eq_ignore_ascii_case(want.trim()) {
            return Err(Text::key("setup.guard_changed")
                .arg("path", path.display())
                .arg("got", got)
                .arg("want", want));
        }
    }
    Ok(())
}

/// A 32-bit program's import table names wccfnet.dll, not IPHLPAPI.DLL, and takes none of the four calls from
/// anywhere else.
pub fn imports(exe: &[u8]) -> Result<(), Text> {
    let list = import_list(exe).map_err(|e| Text::key("setup.guard_not_program").arg("error", e))?;
    import_rules(&list)
}

/// [`imports`]' rules over the import list; a refusal names only the blocked calls, not the DLL's other ones.
fn import_rules(list: &[(String, Vec<String>)]) -> Result<(), Text> {
    if list.iter().any(|(lib, _)| lib.eq_ignore_ascii_case("iphlpapi.dll")) {
        return Err(Text::key("setup.guard_imports_windows").arg("dll", "IPHLPAPI.DLL"));
    }
    if !list.iter().any(|(lib, _)| lib.eq_ignore_ascii_case(WCCFNET)) {
        return Err(Text::key("setup.guard_not_loaded").arg("dll", WCCFNET));
    }
    if let Some((lib, name)) = list
        .iter()
        .find(|(lib, name)| !lib.eq_ignore_ascii_case(WCCFNET) && name.iter().any(|n| BLOCKED.contains(&n.as_str())))
    {
        let blocked: Vec<&str> = name
            .iter()
            .map(String::as_str)
            .filter(|n| BLOCKED.contains(n))
            .collect();
        return Err(Text::key("setup.guard_blocked")
            .arg("calls", blocked.join(", "))
            .arg("dll", lib));
    }
    Ok(())
}

/// The 2010-11 guard: the kit's hook (wccfk.dll) blocks IpReleaseAddress and IpRenewAddress inside each game program,
/// which loads it through its WINMM.dll import that setup renamed to wccfk.dll.  A program with the original import
/// would load Windows' winmm.dll and run unguarded.  (That the hook is the kit's own copy, the run checks itself.)
pub fn hook_1011(programs: &[PathBuf]) -> Result<(), Text> {
    for exe in programs {
        let data = read(exe)?;
        if forza::setup::imports(&data, b"WINMM.dll\0") {
            return Err(in_file(
                exe,
                Text::key("setup.guard_imports_windows").arg("dll", "WINMM.dll"),
            ));
        }
        if !forza::setup::imports(&data, b"wccfk.dll\0") {
            return Err(in_file(
                exe,
                Text::key("setup.guard_not_loaded").arg("dll", "wccfk.dll"),
            ));
        }
    }
    Ok(())
}

/// (DLL, the functions imported from it by name) for each import descriptor.
pub(crate) fn import_list(exe: &[u8]) -> object::Result<Vec<(String, Vec<String>)>> {
    let pe = PeFile32::parse(exe)?;
    let mut out = Vec::new();
    let Some(table) = pe.import_table()? else {
        return Ok(out);
    };
    let mut descs = table.descriptors()?;
    while let Some(d) = descs.next()? {
        let lib = String::from_utf8_lossy(table.name(d.name.get(LE))?).into_owned();
        let first = match d.original_first_thunk.get(LE) {
            0 => d.first_thunk.get(LE),
            rva => rva,
        };
        let mut names = Vec::new();
        let mut thunks = table.thunks(first)?;
        while let Some(t) = thunks.next::<ImageNtHeaders32>()? {
            if let Import::Name(_, name) = table.import::<ImageNtHeaders32>(t)? {
                names.push(String::from_utf8_lossy(name).into_owned());
            }
        }
        out.push((lib, names));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sha(data: &[u8]) -> String {
        Sha256::digest(data).iter().map(|b| format!("{b:02X}")).collect()
    }

    /// A fake setup-hashes.json over two fake files: it holds, a changed file or a missing hash is refused, and so is
    /// no record at all.
    #[test]
    fn the_record_must_match_every_file() {
        let dir = crate::scratch();
        let (a, b) = (dir.path().join("a.exe"), dir.path().join("b.dll"));
        fs::write(&a, b"guarded copy").unwrap();
        fs::write(&b, b"the guard").unwrap();
        let record = dir.path().join(HASHES);
        let files = vec![
            (a.clone(), vec!["a.exe".to_owned(), "guarded".to_owned()]),
            (b.clone(), vec!["b.dll".to_owned()]),
        ];
        assert!(hashes(&record, &files).unwrap_err().en().contains("could not use"));
        let json = serde_json::json!({"a.exe": {"original": "00", "guarded": sha(b"guarded copy")},
                                      "b.dll": sha(b"the guard").to_lowercase()});
        fs::write(&record, json.to_string()).unwrap();
        hashes(&record, &files).unwrap();

        fs::write(&a, b"the original").unwrap();
        let why = hashes(&record, &files).unwrap_err().en();
        assert!(why.contains("a.exe is not the file Setup made"), "{why}");
        fs::write(&a, b"guarded copy").unwrap();

        let json = serde_json::json!({"a.exe": {"original": sha(b"guarded copy")}, "b.dll": sha(b"the guard")});
        fs::write(&record, json.to_string()).unwrap();
        assert!(
            hashes(&record, &files)
                .unwrap_err()
                .en()
                .contains("no hash for a.exe guarded")
        );
        fs::write(&record, "{not json").unwrap();
        assert!(hashes(&record, &files).unwrap_err().en().contains("is damaged"));
        fs::remove_file(&b).unwrap();
        let json = serde_json::json!({"a.exe": {"guarded": sha(b"guarded copy")}, "b.dll": sha(b"the guard")});
        fs::write(&record, json.to_string()).unwrap();
        assert!(hashes(&record, &files).unwrap_err().en().contains("b.dll"));
    }

    /// The list holds the match engine and dmath.dll in both folders: a changed engine or DLL is refused, and so is a
    /// record from before det-math (no hash for them: setup must run again).
    #[test]
    fn the_engine_and_dmath_dll_are_checked() {
        let dir = crate::scratch();
        let (game, seat) = (dir.path().join("game"), dir.path().join("seat1"));
        let (client, control, engine) = ("client.exe", "control.exe", "match_Release.exe");
        let names = [client, control, WCCFNET, ICMP, engine, DMATH];
        for d in [&game, &seat] {
            fs::create_dir_all(d).unwrap();
            for n in names {
                fs::write(d.join(n), n).unwrap();
            }
        }
        let list = files(&game, &seat, [client, control, engine]);
        for n in [engine, DMATH] {
            assert!(list.iter().any(|(p, _)| *p == game.join(n)) && list.iter().any(|(p, _)| *p == seat.join(n)));
        }
        let record = dir.path().join(HASHES);
        let mut json = serde_json::json!({
            client: {"guarded": sha(client.as_bytes())},
            control: {"guarded": sha(control.as_bytes())},
            format!("seat1/{client}"): sha(client.as_bytes()),
            WCCFNET: sha(WCCFNET.as_bytes()),
            ICMP: sha(ICMP.as_bytes()),
        });
        fs::write(&record, json.to_string()).unwrap();
        let why = hashes(&record, &list).unwrap_err().en();
        assert!(why.contains("no hash for match_Release.exe guarded"), "{why}");
        json[engine] = serde_json::json!({"original": "00", "guarded": sha(engine.as_bytes())});
        json[DMATH] = sha(DMATH.as_bytes()).into();
        fs::write(&record, json.to_string()).unwrap();
        hashes(&record, &list).unwrap();
        for (d, n) in [(&seat, DMATH), (&game, engine), (&seat, engine), (&game, DMATH)] {
            fs::write(d.join(n), b"changed").unwrap();
            let why = hashes(&record, &list).unwrap_err().en();
            assert!(why.contains(n) && why.contains("is not the file Setup made"), "{why}");
            fs::write(d.join(n), n).unwrap();
        }
    }

    #[test]
    fn a_2010_11_program_must_load_the_hook() {
        let dir = crate::scratch();
        let exe = dir.path().join("client.exe");
        fs::write(&exe, b"MZ nothing").unwrap();
        let why = hook_1011(&[exe]).unwrap_err().en();
        assert!(why.contains("does not load wccfk.dll"), "{why}");
        let why = hook_1011(&[dir.path().join("gone.exe")]).unwrap_err().en();
        assert!(why.contains("gone.exe"), "{why}");
    }

    /// A blocked call taken from another DLL is refused, and the refusal names it but not that DLL's allowed calls.
    #[test]
    fn a_refusal_names_only_the_blocked_calls() {
        let list = |calls: &[&str]| {
            vec![
                (WCCFNET.to_string(), vec!["IpReleaseAddress".to_string()]),
                (
                    "KERNEL32.dll".to_string(),
                    calls.iter().map(|c| c.to_string()).collect(),
                ),
            ]
        };
        let why = import_rules(&list(&["ExitProcess", "IpRenewAddress"]))
            .unwrap_err()
            .en();
        assert_eq!(why, "it imports IpRenewAddress from KERNEL32.dll");
        import_rules(&list(&["ExitProcess", "Sleep"])).unwrap();
    }

    #[test]
    fn not_a_program_is_refused() {
        assert!(
            imports(b"MZ nothing")
                .unwrap_err()
                .en()
                .contains("not a 32-bit Windows program")
        );
    }
}
