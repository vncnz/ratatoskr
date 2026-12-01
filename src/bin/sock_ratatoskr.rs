use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use chrono::Utc;
use ratatoskr::utils::{log_to_file, write_json_atomic};

use std::fs;
use clap::{crate_name, crate_version, Parser};
use std::panic;

use ratatoskr::{DiskStats, EmbeddedDisplayStats, NetworkStats, RamStats, SystemStats, dbg_println};
use ratatoskr::sysutils::*;

use std::sync::{mpsc};
use std::os::unix::net::{UnixListener, UnixStream};
use std::io::Write;
use ratatoskr::config::Config;

fn send_burst (s: &SystemStats, tx: mpsc::Sender<String>) {
    println!("{}", "About to send burst".red());

    // Sending only resources with a pooling time longer than 1s
    let fields: [(&str, serde_json::Value); 12] = [
        ("ram", serde_json::json!(s.ram)),
        ("disk", serde_json::json!(s.disk)),
        ("temperature", serde_json::json!(s.temperature)),
        ("weather", serde_json::json!(s.weather)),
        ("loadavg", serde_json::json!(s.loadavg)),
        ("volume", serde_json::json!(s.volume)),
        ("battery", serde_json::json!(s.battery)),
        ("network", serde_json::json!(s.network)),
        ("display", serde_json::json!(s.display)),
        ("bt-batteries", serde_json::json!(s.bluetooth_batteries)),
        ("countdown", serde_json::json!(s.countdown)),
        ("pipewire", serde_json::json!(s.pipewire))
    ];

    // send("burst start".to_string(), value::Value::Null, Some(tx.clone()));

    // println!("{:?}", fields);
    for (key, value) in fields {
        if value.is_null() {
            continue;
        }
        // println!("Burst - sending {}", key);
        // println!("sending {key}");
        let _ = send(key.to_string(), value, Some(tx.clone()));
        // println!("Burst - sent {}? {}", key, sent);
    }
    // send("burst end".to_string(), value::Value::Null, Some(tx.clone()));
    println!("Burst sent");
}

pub fn start_socket_dispatcher(
    sock_path: &str,
    s: Arc<Mutex<SystemStats>>
) -> std::io::Result<mpsc::Sender<String>> {
    let _ = fs::remove_file(sock_path);
    let listener = UnixListener::bind(sock_path)?;
    listener.set_nonblocking(true)?;
    let clients = Arc::new(Mutex::new(Vec::<UnixStream>::new()));

    let (tx, rx) = mpsc::channel::<String>();
    let clients_accept = Arc::clone(&clients);
    let tx_clone = tx.clone();

    // Thread che accetta nuovi client
    thread::spawn(move || {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    println!("{} New client connected", chrono::Local::now().format("%H:%M:%S%.3f"));
                    stream.set_nonblocking(true).ok();
                    clients_accept.lock().unwrap().push(stream);
                    println!("About to lock s and send burst");
                    if let Ok(data) = s.lock() {
                        // thread::sleep(Duration::from_millis(2000));
                        send_burst(&data, tx_clone.clone());
                        // tx_clone.send("burst".into()).ok();
                    }
                    println!("Unlocked s");
                }
                Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(100));
                }
                Err(e) => eprintln!("Accept error: {e}"),
            }
        }
    });

    // Thread che invia i messaggi ai client
    let clients_send = Arc::clone(&clients);
    thread::spawn(move || {
        for msg in rx {
            // eprintln!("msg in rx {:?}", msg);
            let mut lock = clients_send.lock().unwrap();
            // eprintln!("rx len {}, sending msg {:?}", lock.len(), msg);
            lock.retain_mut(|c| {
                // eprintln!("lock.retain_mut");
                if let Err(e) = c.write_all(format!("{}\n", msg).as_bytes()) {
                    eprintln!("Disconnected client ({e})");
                    return false;
                }
                true
            });
        }
    });

    Ok(tx)
}

fn send (name: String, value: serde_json::Value, tx: Option<mpsc::Sender<String>>) -> bool {
    // println!("{} Sending {}", Local::now().format("%Y-%m-%d %H:%M:%S%.3f"), name);
    match tx {
        Some(ttx) => {
            let json_val = serde_json::to_value(&value).unwrap_or_default();
            let mut warn = json_val.get("warn").and_then(|v| v.as_f64()).unwrap_or(1.0);
            if name == "pipewire" {
                let mic_empty = json_val.get("mic_active").and_then(|v| v.as_array()).is_none_or(|v| v.is_empty());
                let camera_empty = json_val.get("camera_active").and_then(|v| v.as_array()).is_none_or(|v| v.is_empty());
                warn = if mic_empty && camera_empty { 0.0 } else { 1.0 };
            }
            let icon = json_val.get("icon").and_then(|v| v.as_str()).unwrap_or("");

            /* if name == "bt-batteries" {
                println!("\n\n{name} {warn} {icon} {json_val}\n\n");
            } */

            let msg = serde_json::json!({
                "resource": name,
                "warning": warn,
                "icon": icon,
                "data": serde_json::to_value(&value).unwrap()
            });
            let json = msg.to_string();
            // let json = serde_json::to_string(&value).unwrap();
    
            if ttx.clone().send(json).is_err() {
                false
            } else {
                true
            }
        },
        _ => {
            false
        }
    }

}


macro_rules! stat_updater { // New version, standby-proof!
    ($stats:expr, $interval:expr, $getter:expr, $field:ident, $check_sleep:expr, $comparator:expr, $tx:expr, $name:expr) => {
        {
            let stats = Arc::clone(&$stats);
            let tx = $tx.clone();
            thread::spawn(move || {
                let mut last_update = Utc::now() - $interval;
                let sleep_time = if $check_sleep { std::cmp::min($interval, Duration::from_secs(1)) } else { $interval };
                loop {
                    let run_now = if $check_sleep { Utc::now() >= last_update + $interval } else { true };
                    /* if $check_sleep {
                        println!("{:?} {:?}", Utc::now(), last_update + $interval);
                    } */
                    if run_now {
                        let new_value = $getter();

                        if let Ok(mut data) = stats.lock() {

                            if new_value.is_some() {
                                last_update = Utc::now();

                                let should_send = match (&data.$field, &new_value) {
                                    (Some(old), Some(new)) => $comparator(old, new),
                                    _ => true
                                };

                                if should_send {
                                    let json_val = serde_json::to_value(&new_value).unwrap_or_default();
                                    if !send($name.to_string(), json_val, tx.clone()) {
                                        eprintln!("Dispatcher terminato, chiudo thread di {}", $name);
                                        break;
                                    }
                                }
                            }
                            data.$field = new_value;
                        }




                        /* let value = $getter();
                        if let Ok(mut data) = stats.lock() {
                            if value.is_some() {
                                last_update = Utc::now();
                                // warn = value.as_ref().unwrap().warn;
                                // icon = value.as_ref().unwrap().icon;
                                let json_val = serde_json::to_value(&value).unwrap_or_default();
                                if !send($name.to_string(), json_val, tx.clone()) {
                                    eprintln!("Dispatcher terminato, chiudo thread di {}", $name);
                                    break;
                                }
                            }

                            data.$field = value;
                        } */
                    }
                    std::thread::sleep(sleep_time);
                }
            });
        }
    };
}

fn always_changed<T>(_: &T, _: &T) -> bool {
    true
}

fn ram_changed (old: &RamStats, new: &RamStats) -> bool {
    old.mem_percent.abs_diff(new.mem_percent) >= 1 || old.swap_percent.abs_diff(new.swap_percent) >= 1
}

fn brightness_changed (old: &EmbeddedDisplayStats, new: &EmbeddedDisplayStats) -> bool {
    old.brightness_current != new.brightness_current
}

fn network_changed (old: &NetworkStats, new: &NetworkStats) -> bool {
    old.signal != new.signal || old.ip != new.ip || old.ssid != new.ssid // || old.iface != new.iface
}

fn disk_changed (old: &DiskStats, new: &DiskStats) -> bool {
    old.used_percent != new.used_percent
}

#[derive(Debug, Parser)]
#[command(disable_version_flag = true, about = "Zero-config system HUD for Wayland", long_about = None)]
struct Args {
    /* /// Sets a custom config file
    #[arg(short, long, value_name = "FILE")]
    config: Option<PathBuf>, */

    //#[arg(short, long, default_value_t = 1)]
    //count: u8,

    #[arg(short = 'v', long, help = "Print version")]
    version: bool,
}

fn main() {
    ratatoskr::app::run();
}