//! Setup, undo and the game's text for Launcher.exe and the run, in this process (`forza::setup`, `forza::text`; before
//! 2026-10-20, setup.py and english.py run by the kit's Python).  Each is refused while a game program runs from the
//! game's folders, as the scripts refused; the lines go to the `Ui` one by one.  The exit codes are the scripts': 0 done,
//! 1 failed, 2 no game (not set up), and [`RUNNING`].  Their own lines are `run::Text`: the player's language in the window,
//! English in the logs, and so are forza's (`forza::Line`, [`tell_line`]).

use std::path::Path;

use forza::setup::{e1718, find_edition_game, kit_setup};
use forza::text::{self, Lang, Mode};

use crate::run::{Text, Ui, tell, tell_line};
use crate::{Kit, choices, procs, run};

/// Refused: a game program runs from the game's folders.
pub const RUNNING: i32 = 3;

/// The refusal's line for a step: `launcher.run_running_undo`, `_setup` or `_text`.
fn running(game: &Path, what: &'static str, ui: &dyn Ui) -> bool {
    let on = !procs::game_processes(game).is_empty();
    if on {
        tell(ui, "  FAIL  ", &Text::key(what));
    }
    on
}

fn undo_or_setup(undo: bool) -> &'static str {
    if undo {
        "launcher.run_running_undo"
    } else {
        "launcher.run_running_setup"
    }
}

/// The kit's admission for a step from Launcher (`run::Admission`), held for the whole step: refused while a run of this
/// kit starts or is on, in any Launcher window.
fn admitted(kit: &Kit, what: &'static str, ui: &dyn Ui) -> Option<run::Admission> {
    let a = run::admit(kit).filter(|_| !run::any_on(kit));
    if a.is_none() {
        tell(ui, "  FAIL  ", &Text::key(what));
    }
    a
}

/// Set up (`undo` false) or undo the game in `folder` (an empty one: the game data\settings.json records).
pub fn game_folder(kit: &Kit, folder: &str, undo: bool, ui: &dyn Ui) -> i32 {
    let Some(_admitted) = admitted(kit, undo_or_setup(undo), ui) else {
        return RUNNING;
    };
    folder_step(kit, folder, undo, ui)
}

/// [`game_folder`] inside a start, which holds the admission and is on.
pub(crate) fn folder_step(kit: &Kit, folder: &str, undo: bool, ui: &dyn Ui) -> i32 {
    let ed = kit.edition();
    let folder = if folder.trim().is_empty() {
        choices::setting(&kit.settings_file(), "game").unwrap_or_default()
    } else {
        folder.to_owned()
    };
    if let Some(game) = find_edition_game(ed, &folder)
        && running(&game, undo_or_setup(undo), ui)
    {
        return RUNNING;
    }
    kit_setup(ed, kit.dir(), &folder, undo, false, &|lead, l| tell_line(ui, lead, l))
}

/// 2017-18, before a start's guard check: why its runtime needs setup again. An older Forza-WCCF set it up (an update,
/// new files unzipped over it; `e1718::stale`), or else `check`, the guard check, refuses it (no or an unreadable
/// setup-hashes.json, a guarded file an update or an antivirus put back). None: it passes as it is.
pub(crate) fn why_again(kit: &Kit, game: &Path, check: impl Fn() -> Result<(), Text>) -> Option<Text> {
    match e1718::stale(kit.dir(), game) {
        Some(why) => Some(Text::key("launcher.run_setup_again").part("why", why.into())),
        None => check()
            .err()
            .map(|why| Text::key("launcher.run_setup_guard").part("why", why)),
    }
}

/// 2017-18 inside a start: the runtime set up again once with `set_up` (`run::Params::setup_1718`), `why` said first
/// and its result after. False: it could not be, and nothing may start.
pub(crate) fn again(
    kit: &Kit,
    game: &Path,
    why: &Text,
    set_up: fn(&Path, &Path) -> Result<(), Text>,
    ui: &dyn Ui,
) -> bool {
    tell(ui, "", why);
    if running(game, "launcher.run_running_setup", ui) {
        return false;
    }
    match set_up(kit.dir(), game) {
        Ok(()) => {
            tell(ui, "  ok    ", &Text::key("launcher.run_setup_again_done"));
            true
        }
        Err(e) => {
            tell(
                ui,
                "  FAIL  ",
                &Text::key("launcher.run_setup_again_failed").part("why", e),
            );
            false
        }
    }
}

/// What a start's [`again`] runs for the game: setup's game part, as SET UP runs it (`e1718::setup_game`).  The card
/// catalogue is the panel's card browser only, so it is not part of it: a start makes it after this (see
/// `run::start`), and a build that fails is its note, never a refusal.
pub fn setup_1718(kit: &Path, game: &Path) -> Result<(), Text> {
    e1718::setup_game(kit, game, &e1718::Spec::game())
        .map(drop)
        .map_err(|e| e.0.into())
}

/// The card catalogue of the game (`overlay\catalogue.tsv`, `e1718::setup_catalogue`): made from the game when the
/// play folder has none, kept as it is when it has one (an older kit set the folder up before the catalogue existed).
/// A start makes it too, when the folder it copied lacks it.
pub(crate) fn catalogue_1718(kit: &Path, game: &Path) -> Result<(), forza::Line> {
    e1718::setup_catalogue(kit, game, false, &|_: &str, _: &forza::Line| {}).map_err(|e| e.0)
}

/// The game's text into `lang`: "en" English, "it" Italian, "" the original Japanese.
pub fn game_text(kit: &Kit, lang: &str, ui: &dyn Ui) -> i32 {
    let Some(_admitted) = admitted(kit, "launcher.run_running_text", ui) else {
        return RUNNING;
    };
    text_step(kit, lang, ui)
}

/// [`game_text`] inside a start, which holds the admission and is on.
pub(crate) fn text_step(kit: &Kit, lang: &str, ui: &dyn Ui) -> i32 {
    let ed = kit.edition();
    let recorded = choices::setting(&kit.settings_file(), "game").unwrap_or_default();
    let Some(game) = find_edition_game(ed, &recorded) else {
        tell(ui, "", &Text::key("launcher.run_not_set_up"));
        return 2;
    };
    if running(&game, "launcher.run_running_text", ui) {
        return RUNNING;
    }
    let (mode, lang) = match lang {
        "en" => (Mode::On, Lang::En),
        "it" => (Mode::On, Lang::It),
        _ => (Mode::Off, Lang::En),
    };
    text::run(
        ed,
        &game,
        &kit.data().join("english_backup"),
        kit.dir(),
        mode,
        lang,
        &|lead, l| tell_line(ui, lead, l),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scratch;

    /// A play folder set up by an older kit has no catalogue.tsv, and the board then shows no cards: the start builds it
    /// (this is the call `run::start` makes) and leaves the one already there as it is.
    #[test]
    fn a_missing_catalogue_is_built_and_a_present_one_kept() {
        let kit = scratch();
        let game = kit.path().join("game");
        std::fs::create_dir_all(&game).unwrap();
        let overlay = kit.path().join(crate::Edition::E1718.layout().overlay);
        std::fs::create_dir_all(&overlay).unwrap();
        // no catalogue, and no game files to make one from: the build is tried (not skipped as already made), and its
        // failure is only the start's note, never a refusal
        let err = catalogue_1718(kit.path(), &game).unwrap_err();
        assert_eq!(err, forza::Line::key("setup.err_catalogue"));
        let cat = overlay.join("catalogue.tsv");
        assert!(!cat.exists(), "a failed build leaves no file: {err:?}");
        std::fs::write(&cat, "card_no\tname\n").unwrap();
        catalogue_1718(kit.path(), &game).unwrap();
        assert_eq!(
            std::fs::read_to_string(&cat).unwrap(),
            "card_no\tname\n",
            "one there is not built again"
        );
    }

    /// A `Ui` in one language that keeps the cause the status line gets.
    struct Cause(forza_ui::Lang, std::cell::RefCell<String>);

    impl Ui for Cause {
        fn say(&self, _: &str) {}
        fn lang(&self) -> forza_ui::Lang {
            self.0
        }
        fn cause(&self, why: &str) {
            why.clone_into(&mut self.1.borrow_mut());
        }
    }

    /// A 2010-11 game folder with other programs in it: SET UP's cause is in the player's language (#438).
    #[test]
    fn a_wrong_2010_11_game_is_refused_in_the_players_language() {
        let top = scratch();
        let game = top.path().join("extracted");
        std::fs::create_dir_all(&game).unwrap();
        for exe in ["client_Release.exe", "control_Release.exe", "match_Release.exe"] {
            std::fs::write(game.join(exe), b"another game").unwrap();
        }
        let kit = Kit::at(top.path().join("kit"));
        let [en, it, ja] = forza_ui::Lang::ALL.map(|lang| {
            let ui = Cause(lang, Default::default());
            assert_eq!(folder_step(&kit, &game.display().to_string(), false, &ui), 1);
            ui.1.into_inner()
        });
        assert!(en.contains("is not Rev D"), "{en}");
        assert!(it.contains("non è la Rev D"), "{it}");
        assert!(ja.contains("Rev D ではありません"), "{ja}");
    }

    /// Each reason a start sets the game up again is in the player's language, whole (#438).
    #[test]
    fn why_setup_runs_again_is_said_in_the_players_language() {
        let top = scratch();
        let kit = Kit::at(top.path().join("kit"));
        let (game, seat) = (top.path().join("rt/game"), top.path().join("rt/seat1"));
        for d in [&kit.dir().join("bin"), &game, &seat] {
            std::fs::create_dir_all(d).unwrap();
        }
        let record = top.path().join("rt/setup-hashes.json");
        let said = |english: &str| {
            let check = || crate::guard::check(&game, &seat, "client.exe", "control.exe", "match.exe");
            let why = why_again(&kit, &game, check).unwrap();
            let [en, it, ja] = forza_ui::Lang::ALL.map(|lang| why.get(lang));
            assert!(en.contains(english), "{en}");
            for other in [it, ja] {
                assert!(!other.contains(english) && !other.contains("setup."), "{other}");
            }
        };
        std::fs::write(&record, "{}").unwrap();
        said("setup version 1");
        std::fs::remove_file(&record).unwrap();
        said("could not use");
        std::fs::write(&record, "{not json").unwrap();
        said("is damaged");
        let current = format!(
            r#"{{"setup-version": "{}", "client.exe": {{"guarded": "00"}}}}"#,
            e1718::VERSION
        );
        std::fs::write(&record, current).unwrap();
        std::fs::write(game.join("client.exe"), b"put back").unwrap();
        said("is not the file Setup made");
        std::fs::write(kit.dir().join("bin/wccfnet.dll"), b"a newer one").unwrap();
        said("is not this Forza-WCCF's");
    }

    /// Every message of a failed setup or guard check has its own words in each language.
    #[test]
    fn setup_failures_have_words_in_three_languages() {
        for key in [
            "setup.err_file",
            "setup.err_io",
            "setup.err_not_whole",
            "setup.err_missing",
            "setup.err_not_original",
            "setup.err_link",
            "setup.err_seat_not_ours",
            "setup.err_catalogue",
            "setup.err_undo_not_original",
            "setup.err_program",
            "setup.err_already_patched",
            "setup.err_not_rev_d",
            "setup.err_no_winmm",
            "setup.err_link_ntfs",
            "setup.err_undo_text",
            "setup.err_undo_seat",
            "setup.err_undo_link",
            "setup.stale_version",
            "setup.stale_file",
            "setup.guard_record_bad",
            "setup.guard_no_entry",
            "setup.guard_changed",
            "setup.guard_not_program",
            "setup.guard_imports_windows",
            "setup.guard_not_loaded",
            "setup.guard_blocked",
        ] {
            let [en, it, ja] = forza_ui::Lang::ALL.map(|lang| forza_ui::text(lang, key, &[]));
            assert!(en != it && en != ja && !en.contains(key), "{key}: {en} / {it} / {ja}");
        }
    }
}
