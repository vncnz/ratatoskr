use std::{eprintln, panic};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use clap::{crate_name, crate_version, Parser};
use colored::Colorize;

use crate::collector::{spawn_polling, spawn_standby_aware_polling};
use crate::commands::start_command_listener;
use crate::config::Config;
use crate::countdown::Countdown;
use crate::security::start_security_monitor;
use crate::socket::SocketDispatcher;
use crate::{dbg_println, sysutils::*};
use crate::update::ResourceUpdate;
use crate::utils::{log_to_file, write_json_atomic};
use crate::SystemStats;

#[derive(Debug, Parser)]
#[command(disable_version_flag = true, about = "Zero-config system HUD for Wayland", long_about = None)]
struct Args {
    #[arg(short = 'v', long, help = "Print version")]
    version: bool,
}

pub fn run() {
    let args = Args::parse();
    if args.version {
        println!("{} {}", crate_name!(), crate_version!());
        return;
    }

    panic::set_hook(Box::new(|info| {
        eprintln!("PANIC\n{info}");
        let backtrace = std::backtrace::Backtrace::capture();
        eprintln!("{backtrace}");
        log_to_file("PANIC".to_string());
        log_to_file(format!("{info}"));
        log_to_file(format!("{backtrace}"));
    }));

    let config = Config::init("~/.config/ratatoskr/config.json");
    log_to_file(format!("Loaded configuration: {config:?}"));

    let stats = Arc::new(Mutex::new(SystemStats::default()));
    let socket = SocketDispatcher::start("/tmp/ratatoskr.sock", Arc::clone(&stats))
        .expect("Failed to start Ratatoskr socket");

    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(1), get_ram_info, |old, new| old.is_none_or(|old| ram_changed(old, new)));
    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(5), get_disk_info, |old, new| old.is_none_or(|old| disk_changed(old, new)));
    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(1), get_sys_temperatures, |_, _| true);
    spawn_standby_aware_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(600), get_weather, |_, _| true);
    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_millis(500), get_load_avg, |_, _| true);
    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(1), get_battery, |_, _| true);
    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(1), get_network_stats, |old, new| old.is_none_or(|old| network_changed(old, new)));
    spawn_polling(Arc::clone(&stats), socket.clone(), Duration::from_secs(1), get_brightness_stats, |old, new| old.is_none_or(|old| brightness_changed(old, new)));

    let (volume_tx, volume_rx) = std::sync::mpsc::channel();
    spawn_volume_listener(volume_tx);
    let volume_stats = Arc::clone(&stats);
    let volume_socket = socket.clone();
    thread::spawn(move || {
        for volume in volume_rx {
            apply_event(&volume_stats, &volume_socket, ResourceUpdate::Volume(volume));
        }
    });

    let (upower_tx, upower_rx) = std::sync::mpsc::channel();
    spawn_upower_listener(upower_tx);
    let upower_stats = Arc::clone(&stats);
    let upower_socket = socket.clone();
    thread::spawn(move || {
        for upower in upower_rx {
            apply_event(
                &upower_stats,
                &upower_socket,
                ResourceUpdate::Upower(upower),
            );
        }
    });

    let (tx_pipewire, rx_pipewire) = std::sync::mpsc::channel();
    thread::spawn(|| {
        if let Err(e) = start_security_monitor(tx_pipewire) {
            log_to_file(format!("PipeWire listener error: {:?}", e));
            dbg_println!("{}", format!("PipeWire listener error: {:?}", e).red().to_string());
        } else {
            dbg_println!("{}", "PipeWire listener OK".green().to_string());
        }
    });
    let pipewire_stats = Arc::clone(&stats);
    let pipewire_socket = socket.clone();
    thread::spawn(move || {
        for status in rx_pipewire {
            apply_event(
                &pipewire_stats,
                &pipewire_socket,
                ResourceUpdate::Pipewire(status),
            );
        }
    });

    let (tx, rx_cmds) = std::sync::mpsc::channel();
    let _ = start_command_listener(tx, "/tmp/ratatoskr_cmds");
    let command_stats = Arc::clone(&stats);
    let command_socket = socket.clone();
    thread::spawn(move || {
        process_command_events(rx_cmds, command_stats, command_socket);
    });

    loop {
        if let Ok(mut state) = stats.lock() {
            state.written_at = get_unix_time();
            state.metronome = !state.metronome;
        }

        if config.write_json {
            if let Ok(state) = stats.lock() {
                if let Err(error) = write_json_atomic("/tmp/ratatoskr.json", &*state) {
                    log_to_file(format!("Failed to write sysinfo JSON: {error}"));
                    eprintln!("Failed to write sysinfo JSON: {error}");
                }
            }
        }

        thread::sleep(Duration::from_millis(500));
    }
}

fn process_command_events(
    rx_cmds: std::sync::mpsc::Receiver<String>,
    stats: Arc<Mutex<SystemStats>>,
    socket: std::sync::mpsc::Sender<ResourceUpdate>,
) {
    let mut timer = Countdown::new();
    let mut last_timer_refresh = Instant::now();

    loop {
        match rx_cmds.recv_timeout(Duration::from_secs(1)) {
            Ok(cmd) => {
                process_command(&cmd, &mut timer, &stats, &socket);
                last_timer_refresh = Instant::now();
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                if timer.is_active() && last_timer_refresh.elapsed() >= Duration::from_secs(1) {
                    publish_countdown(&stats, &socket, &timer);
                    last_timer_refresh = Instant::now();
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
}

fn process_command(
    cmd: &str,
    timer: &mut Countdown,
    stats: &Arc<Mutex<SystemStats>>,
    socket: &std::sync::mpsc::Sender<ResourceUpdate>,
) {
    println!("cmd to be parsed: {cmd}");

    match cmd.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["timer", value_str] => match timer.fill_from_timespan(value_str) {
            Ok(secs) => {
                publish_countdown(stats, socket, timer);
                eprintln!("Timer set to {} seconds", secs);
            }
            Err(err) => eprintln!("Error setting timer: {err}"),
        },
        /* ["dummy"] => {
            println!("Received dummy command");
        }, */
        /* ["dummy", param1, param2] => {
            println!("Received dummy command with parameters: {param1}, {param2}");
        } */
        _ => eprintln!("Unknown command"),
    }
}

fn apply_event(
    stats: &Arc<Mutex<SystemStats>>,
    socket: &std::sync::mpsc::Sender<ResourceUpdate>,
    update: ResourceUpdate,
) {
    if socket.send(update.clone()).is_ok() {
        if let Ok(mut state) = stats.lock() {
            update.apply(&mut state);
        }
    }
}

fn ram_changed(old: &crate::RamStats, new: &crate::RamStats) -> bool {
    old.mem_percent.abs_diff(new.mem_percent) >= 1
        || old.swap_percent.abs_diff(new.swap_percent) >= 1
}

fn disk_changed(old: &crate::DiskStats, new: &crate::DiskStats) -> bool {
    old.used_percent != new.used_percent
}

fn network_changed(old: &crate::NetworkStats, new: &crate::NetworkStats) -> bool {
    old.signal != new.signal || old.ip != new.ip || old.ssid != new.ssid
}

fn brightness_changed(old: &crate::EmbeddedDisplayStats, new: &crate::EmbeddedDisplayStats) -> bool {
    old.brightness_current != new.brightness_current
}

fn publish_countdown(
    stats: &Arc<Mutex<SystemStats>>,
    socket: &std::sync::mpsc::Sender<ResourceUpdate>,
    timer: &Countdown,
) {
    apply_event(stats, socket, ResourceUpdate::Countdown(timer.snapshot()));
}
