//! launcher::run end to end, without the game: a scratch kit in %TEMP% whose game folder holds the stand-in
//! `fakegame.exe` (from `cargo xtask build`) under names of its own, the run given those names, free ports, scratch
//! scene names and pipes with this test's process id.  Nothing of the game runs; no game port, pipe or name is used.
//! Port of test_watch_late.py and test_setup_state.py's start decisions, plus the card rule and the Prefer-System32
//! refusal.

use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use std::{env, mem, ptr, thread};

use forza::standins::io_board::{CARD_BIT, Shared};
use forza::standins::scenes::Names;
use launcher::Kit;
use launcher::run::{self, Kind, Params, Text, Ui};

/// What the run said (as shown, and the English its logs get), and whether the game is up; `lang` None: English.
#[derive(Default)]
struct Said {
    lines: Mutex<Vec<String>>,
    logged: Mutex<Vec<String>>,
    up: AtomicBool,
    lang: Option<forza_ui::Lang>,
    cause: Mutex<Option<String>>,
}

/// A `Ui` that drops every line.
fn quiet() -> run::Lines<'static> {
    run::Lines(forza_ui::Lang::En, &|_, _| {})
}

impl Ui for Said {
    fn say(&self, line: &str) {
        self.say_logged(line, line);
    }
    fn say_logged(&self, shown: &str, en: &str) {
        println!("{shown}");
        self.lines.lock().unwrap().push(shown.to_owned());
        self.logged.lock().unwrap().push(en.to_owned());
    }
    fn lang(&self) -> forza_ui::Lang {
        self.lang.unwrap_or(forza_ui::Lang::En)
    }
    fn running(&self, up: bool) {
        self.up.store(up, Ordering::Relaxed);
    }
    fn cause(&self, why: &str) {
        *self.cause.lock().unwrap() = Some(why.to_owned());
    }
}

impl Said {
    fn text(&self) -> String {
        self.lines.lock().unwrap().join("\n")
    }

    /// The last cause the run gave (the window's status line names it).
    fn last_cause(&self) -> String {
        self.cause.lock().unwrap().clone().unwrap_or_default()
    }
}

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
}

/// A stand-in from the kit build, copied as `name`.
fn stand_in(exe: &str, to: &Path) {
    built_copy("2010-11/source/build", exe, to);
}

/// A file of a staged kit (`target/kit/<from>/<exe>`), copied to `to`.
fn built_copy(from: &str, exe: &str, to: &Path) {
    let built = Path::new("../../target/kit").join(from).join(exe);
    assert!(
        built.is_file(),
        "{} is missing: run cargo xtask build first",
        built.display()
    );
    fs::create_dir_all(to.parent().unwrap()).unwrap();
    fs::copy(&built, to).unwrap();
}

/// A kit set up for a game folder of stand-ins: `top\kit`, `top\game\extracted`, `top\game\seat1`.
fn scratch_kit(top: &Path) -> (Kit, PathBuf) {
    let kit = top.join("kit");
    let game = top.join(r"game\extracted");
    let seat = top.join(r"game\seat1");
    for d in [
        kit.join(r"data\cache"),
        kit.join("programs"),
        game.join(r"data\motion\launcherMotion\xscn"),
        seat.clone(),
    ] {
        fs::create_dir_all(d).unwrap();
    }
    fs::write(kit.join(r"data\cache\catalogue.tsv"), b"").unwrap();
    let settings = serde_json::json!({ "game": game.display().to_string() });
    fs::write(kit.join(r"data\settings.json"), settings.to_string()).unwrap();
    for dir in [kit.join("programs"), game.clone(), seat.clone()] {
        fs::write(dir.join("wccfk.dll"), b"this kit's hook").unwrap();
    }
    fs::write(seat.join(".wccf-kit"), b"").unwrap();
    // a start refuses without them; the game starts FPR_Emu, and a panel that does not load never stops a run
    for n in ["FPR_Emu.exe", "forza_panel.dll"] {
        fs::write(kit.join("programs").join(n), b"a stand-in").unwrap();
    }
    stand_in("fakegame.exe", &game.join("standin_client.exe"));
    stand_in("fakegame.exe", &seat.join("standin_client.exe"));
    for n in ["standin_control.exe", "standin_match.exe"] {
        fs::write(game.join(n), b"never run").unwrap();
    }
    for dir in [&game, &seat] {
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join(r"local\client_user_option.conf"),
            b"CONTROL_IP=127.0.0.1\r\nMATCH_IP=127.0.0.1\r\nSATELLITE_NO=1\r\n",
        )
        .unwrap();
    }
    (Kit::at(kit), seat)
}

/// A card folder from an older version, with one picture in it: a start that makes the pictures wipes it.
fn old_pictures(kit: &Kit) -> PathBuf {
    let cards = kit.cache().join("cards");
    fs::create_dir_all(&cards).unwrap();
    fs::write(cards.join("source.txt"), "1 game").unwrap();
    fs::write(cards.join("7_f.jpg"), b"old").unwrap();
    cards
}

/// The pictures are made late in a start, after every refusal: a refused or stopped start leaves them as they were.
fn assert_pictures_untouched(cards: &Path, ui: &Said) {
    assert!(cards.join("7_f.jpg").is_file(), "{}", ui.text());
    assert!(!ui.text().contains("card pictures"), "{}", ui.text());
}

fn params(tag: &str, shared: Arc<Shared>) -> Params {
    let pid = std::process::id();
    Params {
        programs: ["standin_client.exe", "standin_control.exe", "standin_match.exe"].map(String::from),
        // a window up 9 s (a close counts once it has been up 5 s), then closed by "the player"; it runs on without it
        seat_args: Some(
            ["version.dll", "wait:9000", "close", "wait:60000"]
                .map(String::from)
                .to_vec(),
        ),
        projector_args: Some(["version.dll", "wait:120000"].map(String::from).to_vec()),
        control_args: Vec::new(),
        window_wait: Duration::from_secs(120),
        match_engines: 4,
        control_port: free_port(),
        relay_port: free_port(),
        seat_port: free_port(),
        logs_dir: env::temp_dir().join(format!("wccftest_logs_{tag}_{pid}")),
        network_ports: [0; 6],
        icc_pipe: format!(r"\\.\pipe\wccftest_icc_{tag}_{pid}"),
        jvs_pipe: format!(r"\\.\pipe\wccftest_jvs_{tag}_{pid}"),
        aime_pipe: format!(r"\\.\pipe\wccftest_aime_{tag}_{pid}"),
        aimedb_port: free_port(),
        gamesvr_port: free_port(),
        scenes: Names::scratch(&format!("wccftest_{tag}_{pid}")),
        maps: None,
        hook_imports: false, // fakegame.exe imports no WINMM.dll; a_program_without_the_hook_starts_nothing checks it
        setup_1718: set_up_nothing,
        run_links: env::temp_dir().join(format!("wccftest_links_{tag}_{pid}")),
        loopback: true,
        shared,
        extra_watch: Default::default(),
    }
}

/// A server's seat desk that gives seat 1 without the projector and answers its pings.
fn seat_desk(port: u16) -> TcpListener {
    let l = TcpListener::bind(("127.0.0.1", port)).unwrap();
    let desk = l.try_clone().unwrap();
    thread::spawn(move || {
        for conn in desk.incoming().flatten() {
            thread::spawn(move || {
                let mut out = conn.try_clone().unwrap();
                for line in BufReader::new(conn).lines() {
                    let Ok(line) = line else { return };
                    let reply = if line.starts_with("WANT") {
                        "SEAT 1 PROJECTOR 0\n"
                    } else {
                        "PONG\n"
                    };
                    if out.write_all(reply.as_bytes()).is_err() {
                        return;
                    }
                }
            });
        }
    });
    l
}

/// Programs running from `dir` (in the form Windows reports them).
fn running_from(dir: &Path) -> Vec<String> {
    let root = launcher::procs::same_form(dir) + "\\";
    launcher::procs::processes()
        .into_iter()
        .filter(|q| launcher::procs::normcase(&q.path).starts_with(&root))
        .map(|q| format!("{} {}", q.name, q.pid))
        .collect()
}

/// Online on a scratch server named `localhost:DESK-PORT`: the cabinet starts, a stop is refused while the club card is in, closing seat 1's
/// window ends the run (nothing of it left in < 30 s), and the end says the player closed it.
#[test]
fn closing_seat_1_ends_the_run_and_the_card_rule_holds() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    let shared = Shared::new();
    shared.set_switches(0, [0, 0], [CARD_BIT, 0]); // the club card is in when the key driver starts
    let p = params("close", shared);
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap(); // "the server answers"
    // written as the lobby lists it: a name, and the seat desk on a port of its own (not p.seat_port)
    let desk_port = free_port();
    let _desk = seat_desk(desk_port);
    let ui = Arc::new(Said::default());
    let kit_dir = kit.dir().to_path_buf();
    let (u, kd) = (ui.clone(), kit_dir.clone());
    let server = format!("localhost:{desk_port}");
    let t = thread::spawn(move || run::command(&Kit::at(kd), &p, &["remote".into(), server], &*u));

    let t0 = Instant::now();
    while !ui.up.load(Ordering::Relaxed) {
        assert!(!t.is_finished(), "the start failed:\n{}", ui.text());
        assert!(
            t0.elapsed() < Duration::from_secs(120),
            "not up in 2 minutes:\n{}",
            ui.text()
        );
        thread::sleep(Duration::from_millis(100));
    }
    let said = ui.text();
    assert!(said.contains("  5/6 seat 1 window up"), "{said}");
    assert!(said.contains(": seat 1"), "{said}");
    assert!(
        !said.contains("has no seat desk"),
        "the claim went to the desk's own port: {said}"
    );
    assert!(run::is_on(&kit, Kind::Run), "the run's lock is held");
    // the pictures command and step wait for the run to end: nothing is rebuilt under the game
    let cards = old_pictures(&kit);
    let other = Said::default();
    assert!(!run::make_pictures(&kit, &params("pics", Shared::new()), &other));
    assert!(other.text().contains("Close its window"), "{}", other.text());
    assert_pictures_untouched(&cards, &other);
    let running = fs::read_to_string(kit.data().join("running.json")).unwrap();
    assert!(
        running.contains("\"server\":\"127.0.0.1\""),
        "the name resolved: {running}"
    );
    assert!(
        running.contains("\"started\"") && !running.contains("processes"),
        "a start stamp: {running}"
    );

    let (code, answer) = run::request(&kit, Kind::Run, "stop").expect("a run is on");
    assert_eq!(code, run::REFUSED, "{answer}");
    assert!(answer.contains("Your club card is IN the reader"), "{answer}");
    let (code, status) = run::request(&kit, Kind::Run, "status").unwrap();
    assert_eq!(code, run::OK);
    assert!(
        status.contains("standin_client.exe") && status.contains("club card: IN the reader"),
        "{status}"
    );

    let asked = Instant::now();
    let rc = t.join().unwrap();
    let said = ui.text();
    assert_eq!(rc, run::OK, "{said}");
    assert!(
        asked.elapsed() < Duration::from_secs(40),
        "{:?}\n{said}",
        asked.elapsed()
    );
    assert!(
        said.contains("A game window was closed - stopping the rest.") || said.contains("No game window is left"),
        "{said}"
    );
    assert!(said.contains("Game closed by the player."), "{said}");
    let logged = std::fs::read_to_string(kit.logs().join("run_launcher.txt")).unwrap_or_default();
    assert!(
        logged.contains("closed by the player"),
        "the run's lines are in run_launcher.txt too:\n{logged}"
    );
    assert!(!run::is_on(&kit, Kind::Run), "the lock went with the run");
    assert!(
        !kit.data().join("running.json").exists(),
        "running.json goes with the run"
    );
    let left = running_from(top.path());
    assert!(left.is_empty(), "nothing of the run is left: {left:?}");
    let seat_log = fs::read_to_string(kit.logs().join("run_seat1.txt")).unwrap();
    assert!(seat_log.contains("its window was closed"), "{seat_log}");
}

/// test_setup_state.py: a game that is not set up stops the start; nothing is started.
#[test]
fn a_game_not_set_up_is_refused() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, seat) = scratch_kit(top.path());
    fs::remove_file(seat.join(".wccf-kit")).unwrap();
    let ui = Said::default();
    let rc = run::command(&kit, &params("unset", Shared::new()), &["local".into()], &ui);
    assert_eq!(rc, run::NOT_SET_UP, "{}", ui.text());
    assert!(ui.text().contains("Not set up yet"), "{}", ui.text());
    assert!(!run::is_on(&kit, Kind::Run));
    // in Italian: the window's line is Italian, the log's English
    let it = Said {
        lang: Some(forza_ui::Lang::It),
        ..Said::default()
    };
    run::command(&kit, &params("unset", Shared::new()), &["local".into()], &it);
    assert!(!it.text().contains("Not set up yet"), "{}", it.text());
    assert!(it.text().contains("CONFIGURA"), "{}", it.text());
    assert!(it.logged.lock().unwrap().iter().any(|l| l.contains("Not set up yet")));
}

/// forza's own setup lines (forza::Line): the window shows them in the player's language, the log in English.
#[test]
fn a_setup_line_is_shown_translated_and_logged_in_english() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _) = scratch_kit(top.path());
    let it = Said {
        lang: Some(forza_ui::Lang::It),
        ..Said::default()
    };
    let nowhere = top.path().join("no game here");
    let rc = launcher::setup::game_folder(&kit, &nowhere.to_string_lossy(), false, &it);
    assert_eq!(rc, 2, "{}", it.text());
    assert!(it.text().contains("nessun file di gioco"), "{}", it.text());
    assert!(!it.text().contains("no WCCF"), "{}", it.text());
    assert!(
        it.last_cause().contains("nessun file di gioco"),
        "the missing files are the cause"
    );
    assert!(
        it.logged
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("no WCCF 2010-11 game files in"))
    );
}

/// test_setup_state.py's ensure_hook: a game whose wccfk.dll is not this kit's is set up once (launcher::setup; the
/// stand-ins are no game it can set up, so that fails and the start stops, saying so); a missing catalogue is only a note.
#[test]
fn an_old_hook_is_set_up_first() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, seat) = scratch_kit(top.path());
    let cards = old_pictures(&kit);
    fs::write(seat.join("wccfk.dll"), b"an older kit's hook").unwrap();
    fs::remove_file(kit.cache().join("catalogue.tsv")).unwrap();
    let ui = Said::default();
    let rc = run::command(&kit, &params("hook", Shared::new()), &["local".into()], &ui);
    let said = ui.text();
    assert_eq!(rc, run::NOT_SET_UP, "{said}");
    assert!(said.contains("Card catalogue not built"), "{said}");
    assert!(said.contains("Updating the game's helper file (wccfk.dll)"), "{said}");
    assert!(said.contains("Setup did not finish"), "{said}");
    assert!(!run::is_on(&kit, Kind::Run));
    assert_pictures_untouched(&cards, &ui); // the repair comes first, and failed
}

/// The 2010-11 guard: with the kit's own wccfk.dll everywhere, a program that does not load it (fakegame.exe has no
/// WINMM.dll import to rename) is no reason to trust the hook copies: setup runs, and nothing starts.
#[test]
fn a_program_without_the_hook_starts_nothing() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _) = scratch_kit(top.path());
    let ui = Said::default();
    let mut p = params("hookimp", Shared::new());
    p.hook_imports = true;
    let rc = run::command(&kit, &p, &["local".into()], &ui);
    let said = ui.text();
    assert_eq!(rc, run::NOT_SET_UP, "{said}");
    assert!(said.contains("Updating the game's helper file (wccfk.dll)"), "{said}");
    assert!(!said.contains("1/6"), "{said}");
    assert!(!run::is_on(&kit, Kind::Run));
}

/// One admission per kit folder: while another thread (another Launcher window) holds it, a start and setup are refused
/// and leave nothing on; once it is free, setup gets past it (and fails on the stand-ins, as no game).
#[test]
fn a_start_and_setup_wait_their_turn() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _) = scratch_kit(top.path());
    let cards = old_pictures(&kit);
    let (held, free) = (std::sync::Barrier::new(2), std::sync::Barrier::new(2));
    thread::scope(|s| {
        s.spawn(|| {
            let admitted = run::admit(&kit).unwrap();
            held.wait();
            free.wait();
            drop(admitted);
        });
        held.wait();
        let ui = Said::default();
        let rc = run::command(&kit, &params("admit", Shared::new()), &["local".into()], &ui);
        let on = run::is_on(&kit, Kind::Run);
        let setup = launcher::setup::game_folder(&kit, "", true, &quiet());
        free.wait(); // before the assertions: a failed one must not leave the thread waiting
        assert_eq!(rc, run::REFUSED, "{}", ui.text());
        assert!(ui.text().contains("another Launcher window"), "{}", ui.text());
        assert!(
            ui.last_cause().contains("another Launcher window"),
            "the refusal is the cause"
        );
        assert_pictures_untouched(&cards, &ui);
        assert!(!on);
        assert_eq!(setup, launcher::setup::RUNNING);
    });
    assert_ne!(
        launcher::setup::game_folder(&kit, "", true, &quiet()),
        launcher::setup::RUNNING
    );
}

/// The pictures command and step (`make_pictures`) take SET UP's admission: refused beside another holder (a run that
/// is on: see closing_seat_1_ends_the_run_and_the_card_rule_holds); the folder stays as it was.
#[test]
fn the_pictures_wait_their_turn() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _) = scratch_kit(top.path());
    let cards = old_pictures(&kit);
    let p = params("pics", Shared::new());
    let ui = Said::default();
    {
        let _held = run::admit(&kit).unwrap();
        // the same thread may admit again (a start's own step): another thread is the other window
        thread::scope(|s| {
            s.spawn(|| assert!(!run::make_pictures(&kit, &p, &ui)));
        });
    }
    assert!(ui.text().contains("Close its window"), "{}", ui.text());
    assert!(ui.last_cause().contains("Close its window"), "a FAIL line is the cause");
    assert_pictures_untouched(&cards, &ui);
}

/// Card pictures that cannot be made name why in the status line (#438): here no game is set up.
#[test]
fn pictures_without_a_game_say_why() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _) = scratch_kit(top.path());
    let nowhere = serde_json::json!({ "game": top.path().join("no game here").display().to_string() });
    fs::write(kit.dir().join(r"data\settings.json"), nowhere.to_string()).unwrap();
    let ui = Said::default();
    assert!(!run::make_pictures(&kit, &params("pics", Shared::new()), &ui));
    assert!(ui.last_cause().contains("No game set up yet"), "{}", ui.text());
}

#[test]
fn nothing_running_says_so() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _) = scratch_kit(top.path());
    let p = params("idle", Shared::new());
    for (words, said) in [
        ("stop", "Nothing running."),
        ("status", "Nothing running."),
        ("show", "No server"),
    ] {
        let ui = Said::default();
        run::command(&kit, &p, &words.split(' ').map(String::from).collect::<Vec<_>>(), &ui);
        assert!(ui.text().contains(said), "{words}: {}", ui.text());
    }
}

/// Run by `prefer_system32_refuses_the_start` in a copy of this test program started with the policy on: the run
/// refuses before anything else (here: before it finds no kit).
#[test]
fn probe_unguarded_start() {
    if env::var_os("FORZA_PROBE_RUN").is_some() {
        let ui = Said::default();
        let kit = Kit::at(env::temp_dir().join(format!("wccf-no-kit-{}", std::process::id())));
        let rc = run::command(&kit, &params("probe", Shared::new()), &["local".into()], &ui);
        let worded = ui.text().contains("Prefer System32 images");
        std::process::exit(if rc == run::UNGUARDED && worded { 7 } else { 8 });
    }
}

/// A Launcher started with "Prefer System32 images" on (as wslhost.exe starts programs) refuses to start the game,
/// saying why.
#[test]
fn prefer_system32_refuses_the_start() {
    use windows_sys::Win32::Foundation::{CloseHandle, FALSE};
    use windows_sys::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, CreateProcessW, DeleteProcThreadAttributeList,
        EXTENDED_STARTUPINFO_PRESENT, GetExitCodeProcess, INFINITE, InitializeProcThreadAttributeList,
        LPPROC_THREAD_ATTRIBUTE_LIST, PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY, PROCESS_INFORMATION, STARTUPINFOEXW,
        UpdateProcThreadAttribute, WaitForSingleObject,
    };
    // PROCESS_CREATION_MITIGATION_POLICY_IMAGE_LOAD_PREFER_SYSTEM32_ALWAYS_ON (winnt.h: 1 << 60)
    let policy: u64 = 1 << 60;
    let exe = env::current_exe().unwrap();
    let line = format!("\"{}\" probe_unguarded_start --exact --test-threads 1", exe.display());
    let mut line: Vec<u16> = std::ffi::OsStr::new(&line).encode_wide().chain([0]).collect();
    let mut block: Vec<u16> = env::vars_os()
        .chain([("FORZA_PROBE_RUN".into(), "1".into())])
        .flat_map(|(k, v)| {
            let mut kv = k;
            kv.push("=");
            kv.push(v);
            kv.encode_wide().chain([0]).collect::<Vec<u16>>()
        })
        .chain([0])
        .collect();
    // SAFETY: the attribute list lives in `list` for the whole call; every pointer outlives CreateProcessW; the
    // handles it returns are closed once.
    unsafe {
        let mut size = 0;
        InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size);
        let mut list = vec![0u8; size];
        let attrs: LPPROC_THREAD_ATTRIBUTE_LIST = list.as_mut_ptr().cast();
        assert!(InitializeProcThreadAttributeList(attrs, 1, 0, &mut size) != 0);
        let set = UpdateProcThreadAttribute(
            attrs,
            0,
            PROC_THREAD_ATTRIBUTE_MITIGATION_POLICY as usize,
            (&raw const policy).cast(),
            size_of::<u64>(),
            ptr::null_mut(),
            ptr::null(),
        );
        assert!(set != 0);
        let mut si: STARTUPINFOEXW = mem::zeroed();
        si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
        si.lpAttributeList = attrs;
        let mut pi: PROCESS_INFORMATION = mem::zeroed();
        let made = CreateProcessW(
            ptr::null(),
            line.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            FALSE,
            EXTENDED_STARTUPINFO_PRESENT | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            block.as_mut_ptr().cast(),
            ptr::null(),
            &si.StartupInfo,
            &mut pi,
        );
        DeleteProcThreadAttributeList(attrs);
        assert!(made != 0, "{}", std::io::Error::last_os_error());
        WaitForSingleObject(pi.hProcess, INFINITE);
        let mut code = 0;
        GetExitCodeProcess(pi.hProcess, &mut code);
        CloseHandle(pi.hProcess);
        CloseHandle(pi.hThread);
        assert_eq!(
            code, 7,
            "the run must refuse with Prefer System32 on, and say so (8 = it did not)"
        );
    }
}

// ---- failure paths (stability first: a crash, a hang, a restart mid-start, a stand-in that cannot start) ----------

/// `words` on a thread: what the run says, and its exit code when it ends.
fn run_on_thread(kit: &Kit, p: Params, words: &[&str]) -> (Arc<Said>, thread::JoinHandle<i32>) {
    let ui = Arc::new(Said::default());
    let (u, kd) = (ui.clone(), kit.dir().to_path_buf());
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let t = thread::spawn(move || run::command(&Kit::at(kd), &p, &words, &*u));
    (ui, t)
}

/// Waits for a line of the run; panics with what it said if the run ends first.
fn wait_said(ui: &Said, t: &thread::JoinHandle<i32>, line: &str, secs: u64) {
    let t0 = Instant::now();
    while !ui.text().contains(line) {
        assert!(!t.is_finished(), "ended before {line:?}:\n{}", ui.text());
        assert!(
            t0.elapsed() < Duration::from_secs(secs),
            "no {line:?} in {secs} s:\n{}",
            ui.text()
        );
        thread::sleep(Duration::from_millis(100));
    }
}

/// After a run: its code, nothing of it left, the lock and running.json gone.
fn ended_clean(kit: &Kit, top: &Path, ui: &Said, t: thread::JoinHandle<i32>, limit: Duration) -> i32 {
    let t0 = Instant::now();
    let rc = t.join().unwrap();
    assert!(t0.elapsed() < limit, "took {:?}:\n{}", t0.elapsed(), ui.text());
    let left = running_from(top);
    assert!(left.is_empty(), "nothing of the run is left: {left:?}\n{}", ui.text());
    assert!(!run::is_on(kit, Kind::Run), "the lock went with the run");
    assert!(
        !kit.data().join("running.json").exists(),
        "running.json goes with the run"
    );
    rc
}

/// A stand-in that hangs: the test program again, no window, asleep for 10 minutes.
#[test]
#[ignore = "a stand-in started by a_seat_that_never_shows_its_window_is_given_up"]
fn hang_stand_in() {
    thread::sleep(Duration::from_secs(600));
}

/// Seat 1 crashes as it starts: the start fails, says why, and stops everything it started.
#[test]
fn a_seat_that_crashes_at_the_start_stops_everything() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, seat) = scratch_kit(top.path());
    stand_in("crashme.exe", &seat.join("standin_client.exe"));
    let p = params("crash", Shared::new());
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(90));
    let said = ui.text();
    assert_eq!(rc, run::FAILED, "{said}");
    assert!(
        said.contains("FAILED: seat 1's window did not come up - see data\\logs\\run_seat1.txt"),
        "{said}"
    );
    assert!(said.contains("Stopping."), "{said}");
    assert_eq!(
        ui.last_cause(),
        "seat 1's window did not come up - see data\\logs\\run_seat1.txt",
        "the failure's reason, not \"Stopping.\""
    );
    let log = fs::read_to_string(kit.logs().join("run_seat1.txt")).unwrap();
    assert!(
        log.contains("SECOND-chance / FATAL"),
        "the crash is in seat 1's log: {log}"
    );
}

/// Seat 1's program imports a DLL that is nowhere: Windows ends it before it runs, and the start names the DLL.
#[test]
fn a_seat_without_one_of_its_dlls_names_it() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, seat) = scratch_kit(top.path());
    importing("cg_gone.dll", &seat.join("standin_client.exe"));
    let p = params("nodll", Shared::new());
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(90));
    assert_eq!(rc, run::FAILED, "{}", ui.text());
    let log = fs::read_to_string(kit.logs().join("run_seat1.txt")).unwrap();
    assert!(log.contains("process exited, exit code 0xC0000135"), "{log}");
    let cause = ui.last_cause();
    assert!(
        cause.starts_with("seat 1's window did not come up. Missing from the game folder: cg_gone.dll."),
        "{cause}"
    );
    assert!(log.contains("missing DLLs: cg_gone.dll"), "{log}");
}

/// The search itself: a DLL that a DLL beside the program imports, and no false names for the api-ms ones or for one in
/// a Microsoft.VC90 folder.
#[test]
fn missing_dlls_are_found_through_the_dlls_beside_the_program() {
    let dir = tempfile::Builder::new().prefix("wccf-").tempdir().unwrap();
    let exe = dir.path().join("game.exe");
    let missing = |dll: &str| {
        importing(dll, &exe);
        launcher::missing_dll::names(&exe)
    };
    assert_eq!(missing("api-ms-x.dll"), [""; 0]);
    assert_eq!(missing("msvcz90.dll"), ["msvcz90.dll"]);
    fs::create_dir(dir.path().join("Microsoft.VC90.CRT")).unwrap();
    fs::write(dir.path().join(r"Microsoft.VC90.CRT\msvcz90.dll"), b"").unwrap();
    assert_eq!(missing("msvcz90.dll"), [""; 0]);
    importing("d3dx9_99.dll", &dir.path().join("cg_here.dll"));
    assert_eq!(missing("CG_here.dll"), ["d3dx9_99.dll"]);
}

/// Seat 1 hangs without a window: given up after its deadline with a snapshot of it, and ended with everything else.
#[test]
fn a_seat_that_never_shows_its_window_is_given_up() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, seat) = scratch_kit(top.path());
    fs::copy(env::current_exe().unwrap(), seat.join("standin_client.exe")).unwrap();
    let mut p = params("hang", Shared::new());
    p.seat_args = Some(["hang_stand_in", "--exact", "--ignored"].map(String::from).to_vec());
    p.window_wait = Duration::from_secs(8);
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(90));
    let said = ui.text();
    assert_eq!(rc, run::FAILED, "{said}");
    assert!(said.contains("FAILED: seat 1's window did not come up"), "{said}");
    let dumps: Vec<String> = fs::read_dir(kit.data().join("dumps"))
        .expect("the hung seat left a snapshot")
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        matches!(&dumps[..], [one] if one.contains("_standin_client_") && one.ends_with("_lean.dmp")),
        "one lean snapshot, which SAVE LOGS sends: {dumps:?}"
    );
    let log = fs::read_to_string(kit.logs().join("run_launcher.txt")).unwrap();
    assert!(log.contains("memory snapshot (did not come up): "), "{log}");
}

/// The projector crashes (a server without a seat desk gives seat 1 the projector): seat 1 plays on; closing it ends
/// the run with WENT_WRONG, and nothing is uploaded anywhere.
#[test]
fn a_crashed_projector_keeps_seat_1_and_is_reported() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    let game = top.path().join(r"game\extracted");
    stand_in("crashme.exe", &game.join("standin_client.exe"));
    let p = params("proj", Shared::new());
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap(); // no seat desk: seat 1 + projector
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    wait_said(
        &ui,
        &t,
        "A game window crashed (see data\\logs\\run_projector.txt)",
        120,
    );
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(60));
    let said = ui.text();
    assert_eq!(rc, run::WENT_WRONG, "{said}");
    assert!(said.contains("has no seat desk: seat 1, projector."), "{said}");
    assert!(!said.contains("Logs sent"), "{said}");
    assert!(
        said.contains("Game ended with a problem: run_projector.txt: the game window went by itself"),
        "{said}"
    );
}

/// SAVE LOGS from the panel: data\savelogs.request taken by the run, the ZIP written to `logs_dir`, and
/// data\savelogs.result answers "ok PATH" for the panel.
#[test]
fn save_logs_request_answers_the_saved_path() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    let mut p = params("savelogs", Shared::new());
    p.logs_dir = top.path().join("Downloads");
    let dir = p.logs_dir.clone();
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    wait_said(&ui, &t, "  5/6 seat 1 window up", 120);
    fs::write(kit.data().join("savelogs.request"), b"save\n").unwrap();
    wait_said(&ui, &t, "Logs saved: ", 30);
    let answer = fs::read_to_string(kit.data().join("savelogs.result")).unwrap();
    let path = Path::new(answer.trim().strip_prefix("ok ").expect(&answer));
    assert_eq!(path.parent(), Some(dir.as_path()), "{answer}");
    assert_eq!(&fs::read(path).unwrap()[..2], b"PK", "{answer}");
    assert!(!kit.data().join("savelogs.request").exists(), "the request was taken");
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(60));
    assert_eq!(rc, run::OK, "{}", ui.text());
}

/// RESTART NOW written while the start is still on (the overlay's wait): taken once the run is up, seat 1's cabinet
/// alone restarts (THIS PC... here ONLINE on the same server), and the run then ends as usual.
#[test]
fn restart_now_mid_start_restarts_the_cabinet() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    fs::write(kit.data().join("panel.txt"), b"play_on=online\nserver=127.0.0.1\n").unwrap();
    let p = params("restart", Shared::new());
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    wait_said(&ui, &t, "  5/6 seat 1 window up", 120);
    fs::write(kit.data().join("restart.request"), b"RESTART NOW - a test\n").unwrap();
    wait_said(&ui, &t, "Seat 1 is back.", 120);
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(60));
    let said = ui.text();
    assert_eq!(rc, run::OK, "{said}");
    assert!(said.contains("Restarting seat 1 only"), "{said}");
    assert_eq!(said.matches("  5/6 seat 1").count(), 2, "{said}");
    assert!(said.contains("Game closed by the player."), "{said}");
    assert!(!kit.data().join("restart.request").exists(), "the request was taken");
}

/// The card reader's pipe is taken (another reader runs): the start stops, says which stand-in, and leaves nothing.
#[test]
fn a_stand_in_that_cannot_start_stops_the_start() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    let p = params("taken", Shared::new());
    let other = forza::standins::io_board::spawn(&p.icc_pipe, Shared::new(), Arc::new(|_: &str| {})).unwrap();
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(60));
    drop(other);
    let said = ui.text();
    assert_eq!(rc, run::FAILED, "{said}");
    assert!(said.contains("FAILED: the card reader did not start"), "{said}");
    // the reason outlives the window: a failed start once left no trace in the log (run 5a, 2026-10-16)
    let logged = std::fs::read_to_string(kit.logs().join("run_launcher.txt")).unwrap_or_default();
    assert!(logged.contains("FAILED: the card reader did not start"), "{logged}");
}

/// A stand-in thread that panics: the supervisor says it in the run log; an essential one stops the run (nothing left,
/// exit 1), one the game can do without leaves the run going until the player closes seat 1.
fn run_with_panicking_stand_in(tag: &str, essential: bool) -> (String, i32) {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    let p = params(tag, Shared::new());
    let thread = thread::spawn(|| panic!("boom"));
    let handle = forza::standins::Handle::new(Arc::new(AtomicBool::new(false)), thread);
    p.extra_watch
        .lock()
        .unwrap()
        .push(("the test stand-in".into(), essential, handle));
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let _desk = seat_desk(p.seat_port);
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(120));
    (ui.text(), rc)
}

#[test]
fn an_essential_stand_in_that_panics_stops_the_run() {
    let (said, rc) = run_with_panicking_stand_in("panic1", true);
    assert_eq!(rc, run::FAILED, "{said}");
    assert!(
        said.contains(
            "the test stand-in stopped (its thread panicked: boom). The game cannot continue without it - stopping."
        ),
        "{said}"
    );
    assert!(said.contains("Stopped: the test stand-in ended."), "{said}");
}

#[test]
fn a_stand_in_the_game_can_do_without_is_said_and_the_run_goes_on() {
    let (said, rc) = run_with_panicking_stand_in("panic2", false);
    assert_eq!(rc, run::OK, "{said}");
    assert!(
        said.contains("the test stand-in stopped (its thread panicked: boom). The game continues without it."),
        "{said}"
    );
    assert!(said.contains("Game closed by the player."), "{said}");
}

/// `server` mode: the control program is a stand-in (the test's own listener holds the control port), `forza-server all`
/// from the kit build is the seat desk and relay; it answers a WANT on the test's port, and stop ends the run
/// with nothing left.
#[test]
fn server_mode_runs_forza_server_and_stop_ends_it() {
    let top = tempfile::Builder::new().prefix("wccf-run-").tempdir().unwrap();
    let (kit, _seat) = scratch_kit(top.path());
    let built = Path::new("../../target/kit/2010-11/programs/forza-server.exe");
    assert!(
        built.is_file(),
        "{} is missing: run cargo xtask build first",
        built.display()
    );
    fs::copy(built, kit.programs().join("forza-server.exe")).unwrap();
    let game = top.path().join(r"game\extracted");
    stand_in("fakegame.exe", &game.join("standin_control.exe"));
    fs::write(game.join(r"local\ctrl_user_option.conf"), b"WAIT_PROJECTOR=1\r\n").unwrap();
    let mut p = params("server", Shared::new());
    p.control_args = ["version.dll", "wait:120000"].map(String::from).to_vec();
    p.match_engines = 0;
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap();
    let seat_port = p.seat_port;
    let (ui, t) = run_on_thread(&kit, p, &["server"]);
    wait_said(&ui, &t, "Server running.", 90);

    let mut conn = std::net::TcpStream::connect(("127.0.0.1", seat_port)).unwrap();
    conn.set_read_timeout(Some(Duration::from_secs(10))).unwrap();
    conn.write_all(b"WANT\n").unwrap();
    let mut reply = String::new();
    BufReader::new(conn).read_line(&mut reply).unwrap();
    assert!(reply.starts_with("SEAT 1 PROJECTOR"), "{reply:?}\n{}", ui.text());
    let desk_log = fs::read_to_string(kit.logs().join("seat_broker.txt")).unwrap();
    assert!(desk_log.contains("listening on TCP"), "{desk_log}");

    let (code, answer) = run::request(&kit, Kind::Server, "stop").expect("a server run is on");
    assert_eq!(code, run::OK, "{answer}\n{}", ui.text());
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(60));
    assert_eq!(rc, run::OK, "{}", ui.text());
}

// ---- 2017-18 ---------------------------------------------------------------------------------------------------

/// fakegame_iphlp.exe with its IPHLPAPI.DLL import renamed to wccfnet.dll, as the 2017-18 setup makes the game's guarded
/// copies (the same bytes: the name and one more NUL in its place).
fn guarded_copy(to: &Path) {
    stand_in("fakegame_iphlp.exe", to);
    let mut exe = fs::read(to).unwrap();
    rename_import(&mut exe, b"iphlpapi.dll\0", b"wccfnet.dll");
    fs::write(to, exe).unwrap();
}

/// fakegame_iphlp.exe with its IPHLPAPI.DLL import renamed to `dll` (12 letters at most).
fn importing(dll: &str, to: &Path) {
    stand_in("fakegame_iphlp.exe", to);
    let mut exe = fs::read(to).unwrap();
    rename_import(&mut exe, b"iphlpapi.dll\0", dll.as_bytes());
    fs::write(to, exe).unwrap();
}

/// `exe`'s one DLL name `old` (with its NUL, any case) overwritten with `new`, NUL-padded to the same length.
fn rename_import(exe: &mut [u8], old: &[u8], new: &[u8]) {
    let at: Vec<usize> = exe
        .windows(old.len())
        .enumerate()
        .filter(|(_, w)| w.eq_ignore_ascii_case(old))
        .map(|(i, _)| i)
        .collect();
    assert_eq!(at.len(), 1, "one import name {}", String::from_utf8_lossy(old));
    assert!(
        new.len() < old.len(),
        "the new name and its NUL fit in the old one's place"
    );
    let slot = &mut exe[at[0]..at[0] + old.len()];
    slot.fill(0);
    slot[..new.len()].copy_from_slice(new);
}

/// The import check on built programs: the stand-in as built imports IPHLPAPI.DLL, the plain fakegame imports no
/// guard, a copy that imports wccfnet.dll but takes the blocked call from another DLL is refused, and only the renamed
/// copy passes.
#[test]
fn the_guard_reads_the_import_table() {
    let dir = tempfile::Builder::new().prefix("wccf-").tempdir().unwrap();
    let (plain, iphlp, guarded, elsewhere) = (
        dir.path().join("plain.exe"),
        dir.path().join("iphlp.exe"),
        dir.path().join("guarded.exe"),
        dir.path().join("elsewhere.exe"),
    );
    stand_in("fakegame.exe", &plain);
    stand_in("fakegame_iphlp.exe", &iphlp);
    guarded_copy(&guarded);
    // KERNEL32.dll's descriptor becomes wccfnet.dll, then IPHLPAPI's (IpRenewAddress) becomes KERNEL32.dll
    stand_in("fakegame_iphlp.exe", &elsewhere);
    let mut exe = fs::read(&elsewhere).unwrap();
    rename_import(&mut exe, b"kernel32.dll\0", b"wccfnet.dll");
    rename_import(&mut exe, b"iphlpapi.dll\0", b"KERNEL32.dll");
    fs::write(&elsewhere, exe).unwrap();
    let check = |p: &Path| launcher::guard::imports(&fs::read(p).unwrap()).map_err(|why| why.en());
    let why = check(&iphlp).unwrap_err();
    assert!(why.contains("still imports IPHLPAPI.DLL"), "{why}");
    let why = check(&plain).unwrap_err();
    assert!(why.contains("does not load wccfnet.dll"), "{why}");
    let why = check(&elsewhere).unwrap_err();
    assert_eq!(why, "it imports IpRenewAddress from KERNEL32.dll");
    check(&guarded).unwrap();
}

fn sha(path: &Path) -> String {
    use sha2::Digest;
    sha2::Sha256::digest(fs::read(path).unwrap())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// A 2017-18 runtime as setup leaves it, of stand-ins: `top\kit` (overlay\, data\; no settings - the
/// game is found beside the kit), `top\game`, `top\seat1` and `top\setup-hashes.json`.
fn scratch_kit_1718(top: &Path) -> Kit {
    let (kit, game, seat) = (top.join("kit"), top.join("game"), top.join("seat1"));
    for d in [kit.join("overlay"), kit.join("data"), seat.clone()] {
        fs::create_dir_all(d).unwrap();
    }
    guarded_copy(&game.join("standin_client.exe"));
    guarded_copy(&game.join("standin_control.exe")); // checked, never run: the tests play on a "server"
    guarded_copy(&seat.join("standin_client.exe"));
    for dir in [&game, &seat] {
        fs::write(dir.join("standin_match.exe"), b"never run").unwrap();
        fs::write(dir.join("dmath.dll"), b"the det-math stand-in").unwrap();
    }
    built_copy("2017-18/bin", "wccfnet.dll", &game.join("wccfnet.dll"));
    built_copy("2017-18/bin", "wccfnet.dll", &seat.join("wccfnet.dll"));
    built_copy("2017-18/bin", "ICMP.DLL", &game.join("ICMP.DLL"));
    built_copy("2017-18/bin", "ICMP.DLL", &seat.join("ICMP.DLL"));
    // a start refuses without them; the game starts FPR_Emu, and a panel that does not load never stops a run.
    fs::create_dir_all(kit.join("bin")).unwrap();
    fs::write(kit.join(r"bin\FPR_Emu.exe"), b"a stand-in").unwrap();
    // the built panel, not a placeholder: wccfnet.dll loads it into the seat, and Windows shows a dialog for a file
    // that is no DLL
    built_copy(
        "2017-18/overlay",
        "forza_panel.dll",
        &kit.join("overlay").join("forza_panel.dll"),
    );
    // setup's copy, or the start sets the runtime up again
    fs::create_dir_all(seat.join("FlatPanelReader_Emulator")).unwrap();
    fs::write(seat.join(r"FlatPanelReader_Emulator\FPR_Emu.exe"), b"a stand-in").unwrap();
    for dir in [&game, &seat] {
        fs::create_dir_all(dir.join("local")).unwrap();
        fs::write(
            dir.join(r"local\client_user_option.conf"),
            b"CONTROL_IP=127.0.0.1\r\nMATCH_IP=127.0.0.1\r\nSATELLITE_NO=1\r\n",
        )
        .unwrap();
    }
    record_1718(top);
    let kit = Kit::at(kit);
    assert_eq!(kit.edition(), launcher::Edition::E1718);
    kit
}

/// setup-hashes.json as setup writes it for the stand-ins of [`scratch_kit_1718`].
fn record_1718(top: &Path) {
    let (game, seat) = (top.join("game"), top.join("seat1"));
    let hashes = serde_json::json!({
        "standin_client.exe": {"original": "-", "guarded": sha(&game.join("standin_client.exe"))},
        "standin_control.exe": {"original": "-", "guarded": sha(&game.join("standin_control.exe"))},
        "wccfnet.dll": sha(&game.join("wccfnet.dll")),
        "ICMP.DLL": sha(&game.join("ICMP.DLL")),
        "seat1/standin_client.exe": sha(&seat.join("standin_client.exe")),
        "standin_match.exe": {"original": "-", "guarded": sha(&game.join("standin_match.exe"))},
        "dmath.dll": sha(&game.join("dmath.dll")),
        "setup-version": forza::setup::e1718::VERSION.to_string(),
    });
    fs::write(top.join("setup-hashes.json"), hashes.to_string()).unwrap();
}

/// Setup's stand-in for a start (`Params::setup_1718`): it changes nothing; each run is a line in `top\set_ups.txt`.
fn set_up_nothing(_kit: &Path, game: &Path) -> Result<(), Text> {
    let mut f = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(game.parent().unwrap().join("set_ups.txt"))
        .map_err(|e| Text::from(e.to_string()))?;
    writeln!(f, "set up").map_err(|e| e.to_string().into())
}

/// [`set_up_nothing`], then seat 1's guarded client and the record made again, as setup makes them.
fn set_up_again(kit: &Path, game: &Path) -> Result<(), Text> {
    set_up_nothing(kit, game)?;
    let top = game.parent().unwrap();
    guarded_copy(&top.join(r"seat1\standin_client.exe"));
    record_1718(top);
    Ok(())
}

fn set_ups(top: &Path) -> usize {
    fs::read_to_string(top.join("set_ups.txt")).map_or(0, |s| s.lines().count())
}

/// A changed guarded program, a record that is gone, or a program that imports IPHLPAPI.DLL: the start is refused
/// before anything of the run exists - no lock, no logs, nothing running.  Each start sets the runtime up again once
/// first (here a setup that repairs nothing), and the guard check after it still decides.
#[test]
fn a_2017_18_kit_that_is_not_guarded_starts_nothing() {
    let top = tempfile::Builder::new().prefix("wccf-1718-").tempdir().unwrap();
    let kit = scratch_kit_1718(top.path());
    let (game, seat) = (top.path().join("game"), top.path().join("seat1"));
    let refused = |what: &str, part: &str| {
        let ui = Said::default();
        let before = set_ups(top.path());
        let rc = run::command(&kit, &params("unguarded", Shared::new()), &["local".into()], &ui);
        let said = ui.text();
        assert_eq!(rc, run::NOT_GUARDED, "{what}: {said}");
        assert_eq!(set_ups(top.path()), before + 1, "{what}: set up again once: {said}");
        assert!(
            said.contains("Setting the game up again first") && said.contains("The game is set up again."),
            "{what}: {said}"
        );
        assert!(
            said.contains("the network protection Forza-WCCF puts in place is missing") && said.contains(part),
            "{what}: {said}"
        );
        assert!(!run::is_on(&kit, Kind::Run));
        assert!(!kit.logs().exists(), "{what}: no logs");
        assert!(running_from(top.path()).is_empty());
    };
    fs::write(seat.join("standin_client.exe"), b"not the guarded copy").unwrap();
    refused("a wrong hash", "is not the file Setup made");
    guarded_copy(&seat.join("standin_client.exe"));

    fs::write(seat.join("ICMP.DLL"), b"pings for real").unwrap();
    refused("a changed ICMP.DLL in seat 1", "ICMP.DLL is not the file Setup made");
    built_copy("2017-18/bin", "ICMP.DLL", &seat.join("ICMP.DLL"));

    fs::write(seat.join("dmath.dll"), b"another det-math").unwrap();
    refused("a changed dmath.dll in seat 1", "dmath.dll is not the file Setup made");
    fs::write(seat.join("dmath.dll"), b"the det-math stand-in").unwrap();
    fs::write(game.join("standin_match.exe"), b"another engine").unwrap();
    refused("a changed match engine", "standin_match.exe is not the file Setup made");
    fs::write(game.join("standin_match.exe"), b"never run").unwrap();

    stand_in("fakegame_iphlp.exe", &game.join("standin_control.exe"));
    let mut record: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(top.path().join("setup-hashes.json")).unwrap()).unwrap();
    record["standin_control.exe"]["guarded"] = sha(&game.join("standin_control.exe")).into();
    fs::write(top.path().join("setup-hashes.json"), record.to_string()).unwrap();
    refused("an unguarded control recorded as guarded", "still imports IPHLPAPI.DLL");

    fs::remove_file(top.path().join("setup-hashes.json")).unwrap();
    refused("no record", "setup-hashes.json (");
}

/// A runtime whose path is not plain ASCII is checked by its real path before any ASCII junction exists (launcher::alias):
/// a changed program is refused, named by its real path, and no junction is made.
#[test]
fn a_2017_18_runtime_in_a_non_ascii_folder_is_checked_by_its_real_path() {
    let top = tempfile::Builder::new()
        .prefix("wccf-1718-テスト游戏-")
        .tempdir()
        .unwrap();
    let kit = scratch_kit_1718(top.path());
    let seat = top.path().join("seat1");
    fs::write(seat.join("standin_client.exe"), b"not the guarded copy").unwrap();
    let p = params("unguarded_cjk", Shared::new());
    let ui = Said::default();
    let rc = run::command(&kit, &p, &["local".into()], &ui);
    let said = ui.text();
    assert_eq!(rc, run::NOT_GUARDED, "{said}");
    assert!(
        said.contains("is not the file Setup made")
            && said.contains(&seat.join("standin_client.exe").display().to_string()),
        "{said}"
    );
    assert!(!p.run_links.exists(), "no junction before the guard passes");
    assert!(!run::is_on(&kit, Kind::Run));
    assert!(running_from(top.path()).is_empty());
}

/// A program an antivirus took (FPR_Emu.exe, the panel) refuses the start with its name, before anything of the run
/// exists; a server-only run needs neither.
#[test]
fn a_2017_18_kit_missing_a_program_starts_nothing() {
    let top = tempfile::Builder::new().prefix("wccf-1718-").tempdir().unwrap();
    let kit = scratch_kit_1718(top.path());
    fs::remove_file(kit.dir().join(r"bin\FPR_Emu.exe")).unwrap();
    let ui = Said::default();
    let rc = run::command(&kit, &params("quarantined", Shared::new()), &["local".into()], &ui);
    let said = ui.text();
    assert_eq!(rc, run::REFUSED, "{said}");
    assert!(
        said.contains("Files missing from the Forza-WCCF folder: FPR_Emu.exe.") && !said.contains("forza_panel.dll"),
        "{said}"
    );
    assert!(!run::is_on(&kit, Kind::Run));
    assert!(!kit.logs().exists(), "no logs");
    assert!(running_from(top.path()).is_empty());
}

/// A runtime an older setup made (here: a record without "setup-version", as before det-math) is set up again before
/// the guard check, said in one line; when that fails (no original game programs here) the start is refused with what to
/// do, before anything of the run exists, and the record stays as it was.
#[test]
fn a_2017_18_runtime_an_older_setup_made_is_set_up_again_or_not_started() {
    let top = tempfile::Builder::new().prefix("wccf-1718-").tempdir().unwrap();
    let kit = scratch_kit_1718(top.path());
    let path = top.path().join("setup-hashes.json");
    let mut record: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    record.as_object_mut().unwrap().remove("setup-version");
    fs::write(&path, record.to_string()).unwrap();
    let before = fs::read(&path).unwrap();
    let ui = Said::default();
    let mut p = params("stale", Shared::new());
    p.setup_1718 = |_, _| Err(Text::Raw("no original game programs here".into()));
    let rc = run::command(&kit, &p, &["local".into()], &ui);
    let said = ui.text();
    assert_eq!(rc, run::NOT_GUARDED, "{said}");
    assert!(
        said.contains("needs the game set up again") && said.contains("setup version 1"),
        "{said}"
    );
    assert!(
        said.contains("Not started: the game could not be set up again") && said.contains("Press SET UP"),
        "{said}"
    );
    assert!(
        said.contains("no original game programs here")
            && !said.contains("the network protection Forza-WCCF puts in place is missing"),
        "{said}"
    );
    assert_eq!(fs::read(&path).unwrap(), before, "the record is untouched");
    assert!(!run::is_on(&kit, Kind::Run));
    assert!(!kit.logs().exists(), "no logs");
    assert!(running_from(top.path()).is_empty());
}

/// 2017-18 on a scratch server copied without its record: set up again once, the guard passes, the Aime reader, AiMeDB,
/// the network and I/O board stand-ins come up, seat 1 starts; closing its window ends the run with nothing left.
#[test]
fn closing_seat_1_ends_the_2017_18_run() {
    let top = tempfile::Builder::new().prefix("wccf-1718-").tempdir().unwrap();
    let kit = scratch_kit_1718(top.path());
    let mut p = params("close1718", Shared::new());
    p.setup_1718 = set_up_again;
    let _control = TcpListener::bind(("127.0.0.1", p.control_port)).unwrap(); // "the server answers"
    let _desk = seat_desk(p.seat_port);
    // no seat in a shared arcade with data\settings.json "shop_1718": false; on when the key is missing
    fs::write(kit.settings_file(), r#"{"shop_1718": false}"#).unwrap();
    let ui = Said::default();
    let rc = run::command(&kit, &p, &["remote".into(), "127.0.0.1".into()], &ui);
    assert_eq!(rc, run::REFUSED, "{}", ui.text());
    assert!(
        ui.text().contains("The shared arcade is off on this PC"),
        "{}",
        ui.text()
    );
    assert!(!kit.logs().exists(), "refused before anything of the run exists");
    fs::write(kit.settings_file(), "{}").unwrap();
    // a runtime copied without its record, its guarded client put back: the start sets it up again once and starts
    fs::remove_file(top.path().join("setup-hashes.json")).unwrap();
    fs::write(top.path().join(r"seat1\standin_client.exe"), b"not the guarded copy").unwrap();
    let aimedb = p.aimedb_port;
    // the stand-in panel never shows a frame: its log says it did, as the real one would
    let shown = Arc::new(AtomicBool::new(false));
    let panel_log = top.path().join(r"seat1\forza_panel.log");
    let writer = {
        let shown = shown.clone();
        thread::spawn(move || {
            while !shown.load(Ordering::Relaxed) {
                if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&panel_log) {
                    let _ = writeln!(f, "first frame shown");
                }
                thread::sleep(Duration::from_millis(200));
            }
        })
    };
    let (ui, t) = run_on_thread(&kit, p, &["remote", "127.0.0.1"]);
    wait_said(&ui, &t, "  6/6 ", 120);
    shown.store(true, Ordering::Relaxed);
    writer.join().unwrap();
    let said = ui.text();
    assert!(
        said.contains("Setting the game up again first") && said.contains("setup-hashes.json ("),
        "{said}"
    );
    assert_eq!(set_ups(top.path()), 1, "set up again once: {said}");
    assert!(said.contains("Starting WCCF 2017-18 from"), "{said}");
    assert!(
        said.contains("cabinet (card file data\\save\\seat1_aime.txt)"),
        "{said}"
    );
    assert!(said.contains("6/6 panels loaded"), "{said}");
    // the kit's overlay has no catalogue.tsv (an older kit set the folder up before it existed): the start tries to
    // make one before its first step, as SET UP does; on these stand-ins that build fails, which is only the note
    let note = said
        .find("Card catalogue not built")
        .unwrap_or_else(|| panic!("{said}"));
    let first = said.find("  1/6 ").unwrap_or_else(|| panic!("{said}"));
    assert!(note < first, "the build is tried before the first step: {said}");
    assert!(
        std::net::TcpStream::connect(("127.0.0.1", aimedb)).is_ok(),
        "AiMeDB listens"
    );
    let rc = ended_clean(&kit, top.path(), &ui, t, Duration::from_secs(60));
    let said = ui.text();
    assert_eq!(rc, run::OK, "{said}");
    assert!(said.contains("Game closed by the player."), "{said}");
    // the start wrote the club's place into the conf, and no region beside it
    let conf = fs::read_to_string(top.path().join(r"game\local\client_user_option.conf")).unwrap();
    assert!(
        conf.contains("TENPO_NAME1=Forza-WCCF") && conf.contains("PREFECTURE_ID1=-1"),
        "{conf}"
    );
    let aime = fs::read_to_string(kit.save().join("seat1_aime.txt")).unwrap();
    assert!(aime.trim().len() >= 20, "the Aime card was made: {aime}");
}
