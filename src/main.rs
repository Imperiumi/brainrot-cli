//! brainrot — terminal short-form video scroller for TikTok, YouTube Shorts
//! and Instagram Reels. Rust + crossterm + serde_json, external yt-dlp/ffmpeg.

mod app;
mod audio;
mod config;
mod feed;
mod player;
mod render;
mod sim;
mod text;
mod ui;
mod width;
mod ytdlp;

use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use crate::app::App;
use crate::config::{Config, Platform};
use crate::render::fmt_bytes;

/// Set by the SIGTERM/SIGHUP handler; the event loop exits on its next tick.
pub static TERMINATE: AtomicBool = AtomicBool::new(false);

#[derive(Default)]
struct Cli {
    help: bool,
    version: bool,
    check: bool,
    demo: bool,
    mute: bool,
    hq: bool,
    platform: Option<Platform>,
    fps: Option<u8>,
    target: Option<String>,
}

fn parse_args(args: &[String]) -> Result<Cli, String> {
    let mut cli = Cli::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let mut take_value = |name: &'static str| -> Result<String, String> {
            i += 1;
            args.get(i)
                .cloned()
                .ok_or_else(|| text::fmt("errors.arg_needs_value", &[("name", name)]))
        };
        match a {
            "-h" | "--help" => cli.help = true,
            "-V" | "--version" => cli.version = true,
            "--check" => cli.check = true,
            "--demo" => cli.demo = true,
            "--mute" => cli.mute = true,
            "--hq" => cli.hq = true,
            "-p" | "--platform" => {
                let v = take_value("--platform")?;
                cli.platform = Some(
                    Platform::from_cli(&v)
                        .ok_or_else(|| text::fmt("errors.unknown_platform", &[("value", &v)]))?,
                );
            }
            "--fps" => {
                let v = take_value("--fps")?;
                let n: u8 = v
                    .parse()
                    .map_err(|_| text::fmt("errors.bad_fps", &[("value", &v)]))?;
                if !(4..=24).contains(&n) {
                    return Err(text::get("errors.fps_range").to_string());
                }
                cli.fps = Some(n);
            }
            "--target" => cli.target = Some(take_value("--target")?),
            other => return Err(text::fmt("errors.unknown_argument", &[("argument", other)])),
        }
        i += 1;
    }
    Ok(cli)
}

fn print_check(platform_override: Option<Platform>) -> ExitCode {
    let (cfg, warn) = config::load();
    if let Some(w) = warn {
        println!("{:<14}: {w}", text::get("cli.check_warning"));
    }
    let platform = platform_override.unwrap_or(cfg.platform);
    println!(
        "{:<14}: v{}",
        if config::hq() {
            "brainrothq"
        } else {
            text::get("cli.check_brand")
        },
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "{:<14}: {}",
        text::get("cli.check_config"),
        config::config_path().display()
    );
    println!(
        "{:<14}: {} ({})",
        text::get("cli.check_platform"),
        platform.label(),
        platform.slug()
    );
    for p in Platform::ALL {
        let acc = cfg.accounts.get(p);
        let target = feed::target_label(p, cfg.targets.get(p));
        let state = if acc.verified && acc.has_login() {
            text::get("cli.state_logged_in")
        } else if acc.has_login() {
            text::get("cli.state_unverified")
        } else {
            text::get("cli.state_anonymous")
        };
        let summary = acc.method.summary();
        println!(
            "  {:<10}  {} {:<22} {} · {}",
            p.slug(),
            text::get("cli.check_target"),
            target,
            state,
            summary
        );
    }
    println!(
        "{:<14}: {}",
        text::get("cli.check_ytdlp"),
        ytdlp::which("yt-dlp")
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| text::get("cli.missing").into())
    );
    println!(
        "{:<14}: {}",
        text::get("cli.check_ffmpeg"),
        ytdlp::which("ffmpeg")
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| text::get("cli.missing").into())
    );
    println!(
        "{:<14}: {}",
        text::get("cli.check_node"),
        ytdlp::which("node")
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| text::get("cli.node_missing").into())
    );
    let audio_line = match audio::backend() {
        Some(name) => ytdlp::which(name)
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| name.to_string()),
        None => text::get("cli.audio_none").to_string(),
    };
    println!("{:<14}: {}", text::get("cli.check_audio"), audio_line);
    println!(
        "{:<14}: {}",
        text::get("cli.check_rss"),
        ytdlp::rss_bytes()
            .map(fmt_bytes)
            .unwrap_or_else(|| text::get("cli.na").into())
    );
    if ytdlp::has("yt-dlp") {
        ExitCode::SUCCESS
    } else {
        println!(
            "{:<14}: {}",
            text::get("cli.check_hint"),
            text::get("cli.hint_install")
        );
        ExitCode::FAILURE
    }
}

fn report_texts_warning() {
    if let Some(w) = text::warning() {
        eprintln!("{}: {w}", text::get("branding.cli_name"));
    }
}

fn main() -> ExitCode {
    // `brainrot --check | head` should die quietly on a closed pipe, not panic
    // with the Rust runtime's ignored-SIGPIPE default.
    #[cfg(unix)]
    unsafe {
        libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        // SIGTERM/SIGHUP flip a flag the event loop checks every tick, so the
        // terminal is restored and decoder/audio children are torn down.
        extern "C" fn on_term(_: libc::c_int) {
            TERMINATE.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let mut sa: libc::sigaction = std::mem::zeroed();
        sa.sa_sigaction = on_term as *const () as usize;
        sa.sa_flags = 0;
        libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
        libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut());
    }
    let mut args_os = std::env::args_os();
    let argv0 = args_os.next().unwrap_or_default();
    config::set_hq(config::argv0_is_hq(&argv0));
    let args: Vec<String> = args_os.map(|a| a.to_string_lossy().into_owned()).collect();
    let cli = match parse_args(&args) {
        Ok(c) => c,
        Err(e) => {
            let name = if config::hq() {
                "brainrothq".to_string()
            } else {
                text::get("branding.cli_name").to_string()
            };
            eprintln!("{name}: {e}\n\n{}", text::get("cli.help"));
            return ExitCode::from(2);
        }
    };
    if cli.hq {
        config::set_hq(true);
    }
    if cli.help {
        println!("{}", text::get("cli.help"));
        return ExitCode::SUCCESS;
    }
    if cli.version {
        let name = if config::hq() {
            "brainrothq".to_string()
        } else {
            text::get("branding.cli_name").to_string()
        };
        println!(
            "{}",
            text::fmt(
                "cli.version_line",
                &[("name", &name), ("version", env!("CARGO_PKG_VERSION"))],
            )
        );
        return ExitCode::SUCCESS;
    }
    report_texts_warning();
    if cli.check {
        return print_check(cli.platform);
    }

    let (mut cfg, warn): (Config, _) = config::load();
    if let Some(w) = warn {
        eprintln!("{}: {w}", text::get("branding.cli_name"));
    }
    if let Some(p) = cli.platform {
        cfg.platform = p;
        let _ = config::save(&cfg);
    }
    if let Some(fps) = cli.fps {
        if config::hq() {
            cfg.hq_fps = fps.clamp(4, 24);
        } else {
            cfg.fps = fps.clamp(4, 24);
        }
    }
    if let Some(t) = &cli.target {
        let p = cli.platform.unwrap_or(cfg.platform);
        cfg.targets.set(p, t.clone());
    }
    if cli.mute {
        cfg.mute = true;
    }
    let app = App::new(cfg, cli.platform, cli.demo);
    match app.run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!(
                "{}: {}",
                text::get("branding.cli_name"),
                text::fmt("errors.terminal", &[("error", &e.to_string())])
            );
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(args: &[&str]) -> Vec<String> {
        args.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn parse_defaults() {
        let c = parse_args(&[]).unwrap();
        assert!(c.platform.is_none());
        assert!(!c.demo);
        assert!(!c.hq);
        assert!(c.fps.is_none());
    }

    #[test]
    fn parse_full() {
        let c = parse_args(&v(&[
            "--platform",
            "tiktok",
            "--fps",
            "8",
            "--demo",
            "--target",
            "cats",
        ]))
        .unwrap();
        assert_eq!(c.platform, Some(Platform::Tiktok));
        assert_eq!(c.fps, Some(8));
        assert!(c.demo);
        assert_eq!(c.target.as_deref(), Some("cats"));
    }

    #[test]
    fn parse_rejects_bad() {
        assert!(parse_args(&v(&["--platform", "myspace"])).is_err());
        assert!(parse_args(&v(&["--fps", "99"])).is_err());
        assert!(parse_args(&v(&["--fps"])).is_err());
        assert!(parse_args(&v(&["--bogus"])).is_err());
        assert!(parse_args(&v(&["--hq"])).unwrap().hq);
    }
}
