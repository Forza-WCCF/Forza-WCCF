//! The hook in the game's programs, the PC stand-in for the cabinet's hardware: one source, four DLLs (Cargo.toml's
//! features). Loaded only by the game's programs, never injected; it patches the import table of the program that
//! loaded it, nothing else. What it does:
//!  - logs every device open, file mapping and DeviceIoControl and passes each on ([`devices`]); with
//!    MXHOOK_RINGEDGE=1 it stands in for the RingEdge devices;
//!  - serves the serial ports MXHOOK_COM names from the card reader's and the I/O board's named pipes ([`serial`]);
//!  - blocks the DHCP release and renew on the host's network card, which dropped the player's LAN, and presents this
//!    PC to the game with one address in the cabinet's network ([`net`]);
//!  - both editions' game programs: answer the server's start of logowin.exe (and the 2017-18 control's of GmSync.exe)
//!    themselves ([`logowin`]);
//!  - control (2010-11 on Windows, 2017-18 on Windows and Wine): gives it the players' messages only whole ([`whole`]);
//!  - 2017-18 control, WCCF_UCLIVE=on (the CPU championship off): the Universal Championship live on the projector
//!    only with a player's club in it ([`uclive`]);
//!  - both editions' game programs: their name lookups and WinInet calls fail for the publisher's network hosts
//!    ([`forza_native::hosts`]; in 2017-18 also for the programs without wccfnet.dll, such as the original test mode);
//!  - a server under Wine (both editions): loads netguard.dll as the second guard ([`net::load_netguard`]); 2010-11
//!    also fixes three faults of control ([`server`]).
//!
//! The portable parts (the batch rules, the fake BIOS area, MXHOOK_COM, the logowin test, the server fixes' rules) build
//! and test on any host; the rest is for the game's 32-bit Windows.
#![cfg_attr(not(target_arch = "x86"), allow(dead_code))]
// This code runs in the game's process, where a panic ends the game: no call that can panic (tests may, clippy.toml)
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::unreachable,
    clippy::todo,
    clippy::unimplemented,
    clippy::string_slice
)]

#[cfg(all(
    target_arch = "x86",
    not(any(
        feature = "e1011",
        feature = "e1718",
        feature = "e1011-server",
        feature = "e1718-server"
    ))
))]
compile_error!(
    "forza-hook is built with --features e1011 (wccfk.dll), e1718 (winmm.dll), e1011-server or e1718-server (a server's winmm.dll)"
);
#[cfg(any(
    all(feature = "e1011", feature = "e1718"),
    all(feature = "e1011", feature = "e1011-server"),
    all(feature = "e1011", feature = "e1718-server"),
    all(feature = "e1718", feature = "e1011-server"),
    all(feature = "e1718", feature = "e1718-server"),
    all(feature = "e1011-server", feature = "e1718-server")
))]
compile_error!(
    "forza-hook: e1011, e1718, e1011-server and e1718-server are four DLLs, one at a time"
);

/// The edition the hook was built for, as its log names it.
#[cfg(target_arch = "x86")]
const EDITION: &str = if cfg!(feature = "e1011") {
    "2010-11"
} else if cfg!(feature = "e1718") {
    "2017-18"
} else if cfg!(feature = "e1011-server") {
    "2010-11 server"
} else {
    "2017-18 server"
};

/// Whether this DLL blocks the publisher's hosts ([`forza_native::hosts`]): every game-side hook. 2017-18's client and
/// control get the block from wccfnet.dll too (the two chain); the original test mode and launcher only from this DLL.
const BLOCKS_HOSTS: bool = cfg!(any(
    feature = "e1011",
    feature = "e1011-server",
    feature = "e1718"
));
// the 2017-18 winmm.dll must keep the block: the build fails without it
#[cfg(feature = "e1718")]
const _: () = assert!(BLOCKS_HOSTS);

mod dmi;
#[cfg_attr(not(feature = "e1011-server"), allow(dead_code))]
mod fixes;
#[cfg_attr(
    not(any(feature = "e1011", feature = "e1718", feature = "e1718-server")),
    allow(dead_code)
)]
mod logowin;
mod ports;
#[cfg_attr(any(feature = "e1011", feature = "e1011-server"), allow(dead_code))]
mod uclive;
#[cfg_attr(feature = "e1011-server", allow(dead_code))]
mod wholemsg;

#[cfg(target_arch = "x86")]
mod devices;
#[cfg(target_arch = "x86")]
mod log;
#[cfg(target_arch = "x86")]
mod net;
#[cfg(target_arch = "x86")]
mod patch;
#[cfg(target_arch = "x86")]
mod serial;
#[cfg(all(target_arch = "x86", feature = "e1011-server"))]
mod server;
#[cfg(all(
    target_arch = "x86",
    any(feature = "e1011", feature = "e1718", feature = "e1718-server")
))]
mod whole;

#[cfg(target_arch = "x86")]
#[unsafe(no_mangle)]
extern "system" fn DllMain(
    inst: windows_sys::Win32::Foundation::HINSTANCE,
    reason: u32,
    _reserved: *mut std::ffi::c_void,
) -> windows_sys::core::BOOL {
    use windows_sys::Win32::System::LibraryLoader::DisableThreadLibraryCalls;
    use windows_sys::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
    if reason == DLL_PROCESS_ATTACH {
        // SAFETY: our own module handle
        unsafe { DisableThreadLibraryCalls(inst) };
        log::open();
        devices::VERBOSE.store(
            log::env_set(windows_sys::w!("MXHOOK_VERBOSE")),
            std::sync::atomic::Ordering::Relaxed,
        );
        if !install() {
            return 0; // the loader then refuses to start the game
        }
    }
    1
}

/// The hooks, in the order the log names them. False (2010-11 and both servers): the DHCP calls may still reach the
/// host.
#[cfg(target_arch = "x86")]
fn install() -> bool {
    use log::log;
    use std::sync::atomic::Ordering::Relaxed;
    #[cfg(any(feature = "e1011-server", feature = "e1718-server"))]
    net::load_netguard();
    let dev = devices::install();
    let (release, renew, dhcp_unsure) = net::install_dhcp();
    #[cfg(feature = "e1011")]
    let create_process = logowin::install();

    // setup (crates/forza/src/setup/e1011.rs) finds the hook by these words in the file
    log!("==== mxhook attached (pid {}) ====", std::process::id());
    log!("edition: {EDITION}");
    #[cfg(feature = "e1011-server")]
    server::install();
    let ringedge = std::env::var("MXHOOK_RINGEDGE").is_ok_and(|v| v == "1");
    devices::RINGEDGE.store(ringedge, Relaxed);
    serial::install();
    if ringedge {
        serial::hook_close();
    }
    log!(
        "RingEdge devices (MXHOOK_RINGEDGE): {}",
        if ringedge { "ON - mxsram" } else { "off" }
    );
    let (host, inet) = net::install_address();
    // after install_address, whose gethostbyname then sits behind the check
    if BLOCKS_HOSTS {
        log!("{}", forza_native::hosts::install(|s| log!("{s}")));
    }
    #[cfg(any(feature = "e1011", feature = "e1718", feature = "e1718-server"))]
    whole::install();
    #[cfg(any(feature = "e1718", feature = "e1718-server"))]
    uclive::install();
    // 2017-18: the kit ships no stand-in logowin.exe any more, so a miss here lets the original's white screen show (on a
    // Linux server, under Xvfb, the original spins a core until control closes it)
    #[cfg(any(feature = "e1718", feature = "e1718-server"))]
    if logowin::install() {
        log!("logowin, GmSync: answered in-process (CreateProcessA hooked)");
    } else {
        log!(
            "logowin, GmSync: NOT HOOKED - CreateProcessA is not imported or could not be patched; a start of logowin.exe or GmSync.exe runs the original"
        );
    }

    let b = u8::from;
    let [cfw, cfa, cfm, ofm, dio] = dev.map(b);
    #[cfg(feature = "e1011")]
    let cp = format!("  CreateProcessA={}", b(create_process));
    #[cfg(not(feature = "e1011"))]
    let cp = "";
    log!(
        "hooks installed: CreateFileW={cfw} CreateFileA={cfa} CreateFileMappingA={cfm} OpenFileMappingA={ofm} DeviceIoControl={dio}  IpRelease={} IpRenew={}{cp}  gethostbyname={} inet_addr={}",
        b(release),
        b(renew),
        b(host),
        b(inet)
    );
    // fail closed (2010-11 and both servers; netguard skips an IPHLPAPI import without a name table): an IP helper
    // import that could not be read or patched may still release the host's lease
    if cfg!(any(
        feature = "e1011",
        feature = "e1011-server",
        feature = "e1718-server"
    )) && dhcp_unsure
    {
        log!(
            "REFUSING TO RUN: the IP helper imports could not be patched, so IpReleaseAddress/IpRenewAddress may reach the host"
        );
        return false;
    }
    true
}
