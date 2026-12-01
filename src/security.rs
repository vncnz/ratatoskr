use std::collections::HashMap;
use std::ffi::CString;
use std::fs;
use std::io::{BufReader, ErrorKind};
use std::os::fd::RawFd;
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::utils::log_to_file;

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct MicCameraStatus {
    pub mic_active: Vec<String>,
    pub camera_active: Vec<String>,
}

pub fn start_pw_monitor(tx: Sender<MicCameraStatus>) -> Result<(), Box<dyn std::error::Error>> {
    thread::spawn(move || {
        let mut child = match Command::new("pw-dump")
            .arg("--monitor")
            .stdout(Stdio::piped())
            .spawn()
        {
            Ok(child) => child,
            Err(error) => {
                log_to_file(format!("PipeWire monitor unavailable: {error}"));
                return;
            }
        };

        let Some(stdout) = child.stdout.take() else {
            log_to_file("PipeWire monitor did not expose stdout".to_string());
            return;
        };

        let reader = BufReader::new(stdout);
        let stream = serde_json::Deserializer::from_reader(reader).into_iter::<Value>();

        let mut active_mics: HashMap<u64, String> = HashMap::new();
        let mut active_cameras: HashMap<u64, String> = HashMap::new();

        for response in stream {
            if let Ok(Value::Array(nodes)) = response {
                let mut changed = false;

                for node in nodes {
                    let id = node["id"].as_u64().unwrap_or(0);
                    let info = &node["info"];

                    if info.is_null() {
                        if active_mics.remove(&id).is_some() {
                            changed = true;
                        }
                        if active_cameras.remove(&id).is_some() {
                            changed = true;
                        }
                        continue;
                    }

                    let props = &info["props"];
                    let state = info["state"].as_str().unwrap_or("");
                    let media_class = props["media.class"].as_str().unwrap_or("");
                    let app_name = props["application.name"]
                        .as_str()
                        .unwrap_or("Unknown App")
                        .to_string();

                    let is_mic = media_class.contains("Stream/Input/Audio");
                    let is_cam = media_class.contains("Stream/Input/Video");

                    if state == "running" {
                        if is_mic {
                            if active_mics.insert(id, app_name.clone()).is_none()
                                || active_mics.get(&id) != Some(&app_name)
                            {
                                changed = true;
                            }
                        } else if is_cam {
                            if active_cameras.insert(id, app_name.clone()).is_none()
                                || active_cameras.get(&id) != Some(&app_name)
                            {
                                changed = true;
                            }
                        }
                    } else {
                        if active_mics.remove(&id).is_some() {
                            changed = true;
                        }
                        if active_cameras.remove(&id).is_some() {
                            changed = true;
                        }
                    }
                }

                if changed {
                    let mut mic_active: Vec<String> = active_mics.values().cloned().collect();
                    let mut camera_active: Vec<String> = active_cameras.values().cloned().collect();
                    mic_active.sort();
                    mic_active.dedup();
                    camera_active.sort();
                    camera_active.dedup();

                    let status = MicCameraStatus {
                        mic_active,
                        camera_active,
                    };
                    log_to_file(format!("{status:?}"));
                    let _ = tx.send(status);
                }
            }
        }

        let _ = child.wait();
    });

    Ok(())
}

/// Starts a kernel-event-based monitor for device access.
///
/// `fanotify` reports actual opens and closes of `/dev/snd/*` and `/dev/video*`.
/// It requires CAP_SYS_ADMIN (typically unavailable to an unprivileged desktop app).
/// When unavailable, the monitor falls back to short-interval procfs inspection.
fn start_fanotify_monitor(tx: Sender<MicCameraStatus>) -> Result<(), Box<dyn std::error::Error>> {
    let fanotify_fd = unsafe {
        libc::fanotify_init(
            (libc::FAN_CLOEXEC | libc::FAN_CLASS_NOTIF | libc::FAN_UNLIMITED_QUEUE | libc::FAN_UNLIMITED_MARKS) as libc::c_uint,
            (libc::O_RDONLY | libc::O_LARGEFILE | libc::O_CLOEXEC) as libc::c_uint,
        )
    };

    if fanotify_fd < 0 {
        return Err(Box::new(std::io::Error::last_os_error()));
    }

    let dev = CString::new("/dev")?;
    let mask = libc::FAN_OPEN | libc::FAN_CLOSE;
    let mark_result = unsafe {
        libc::fanotify_mark(
            fanotify_fd,
            (libc::FAN_MARK_ADD | libc::FAN_MARK_MOUNT) as libc::c_uint,
            mask,
            libc::AT_FDCWD,
            dev.as_ptr(),
        )
    };

    if mark_result < 0 {
        unsafe { libc::close(fanotify_fd) };
        return Err(Box::new(std::io::Error::last_os_error()));
    }

    thread::spawn(move || {
        fanotify_event_loop(fanotify_fd, tx);
        unsafe { libc::close(fanotify_fd) };
    });

    Ok(())
}

fn fanotify_event_loop(fanotify_fd: RawFd, tx: Sender<MicCameraStatus>) {
    let mut mic_pids: HashMap<u32, usize> = HashMap::new();
    let mut camera_pids: HashMap<u32, usize> = HashMap::new();

    // Seed state for devices already opened before the monitor started.
    scan_existing_device_fds(&mut mic_pids, &mut camera_pids);
    send_fanotify_status(&tx, &mic_pids, &camera_pids);

    let mut buffer = vec![0u8; 65536];

    loop {
        let bytes_read = unsafe { libc::read(fanotify_fd, buffer.as_mut_ptr().cast(), buffer.len()) };
        if bytes_read < 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() == ErrorKind::Interrupted {
                continue;
            }
            if error.kind() == ErrorKind::WouldBlock {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            log_to_file(format!("fanotify read failed: {error}"));
            break;
        }
        if bytes_read == 0 {
            break;
        }

        let mut offset = 0usize;
        let bytes_read = bytes_read as usize;

        while offset + std::mem::size_of::<libc::fanotify_event_metadata>() <= bytes_read {
            let metadata_ptr = unsafe {
                buffer.as_ptr().add(offset).cast::<libc::fanotify_event_metadata>()
            };
            let metadata = unsafe { std::ptr::read_unaligned(metadata_ptr) };

            let event_len = metadata.event_len as usize;
            if event_len < std::mem::size_of::<libc::fanotify_event_metadata>()
                || offset + event_len > bytes_read
            {
                break;
            }

            let target = if metadata.fd >= 0 {
                fs::read_link(format!("/proc/self/fd/{}", metadata.fd))
                    .ok()
                    .map(|path| path.to_string_lossy().into_owned())
            } else {
                None
            };

            let pid = metadata.pid as u32;
            if pid == 0 {
                if metadata.fd >= 0 {
                    unsafe { libc::close(metadata.fd) };
                }
                offset += event_len;
                continue;
            }

            let is_capture = target.as_deref().is_some_and(|path| {
                path.starts_with("/dev/snd/pcm") && path.ends_with('c')
            });
            let is_camera = target.as_deref().is_some_and(|path| path.starts_with("/dev/video"));

            if metadata.mask & libc::FAN_OPEN != 0 {
                if is_capture {
                    *mic_pids.entry(pid).or_insert(0) += 1;
                }
                if is_camera {
                    *camera_pids.entry(pid).or_insert(0) += 1;
                }
            } else if metadata.mask & libc::FAN_CLOSE != 0 {
                if is_capture {
                    decrement_count(&mut mic_pids, pid);
                }
                if is_camera {
                    decrement_count(&mut camera_pids, pid);
                }
            }

            if metadata.fd >= 0 {
                unsafe { libc::close(metadata.fd) };
            }
            offset += event_len;

            send_fanotify_status(&tx, &mic_pids, &camera_pids);
        }
    }
}

fn decrement_count(map: &mut HashMap<u32, usize>, pid: u32) {
    if let Some(count) = map.get_mut(&pid) {
        if *count <= 1 {
            map.remove(&pid);
        } else {
            *count -= 1;
        }
    }
}

fn send_fanotify_status(
    tx: &Sender<MicCameraStatus>,
    mic_pids: &HashMap<u32, usize>,
    camera_pids: &HashMap<u32, usize>,
) {
    let mut mic_active: Vec<String> = mic_pids
        .keys()
        .map(|pid| get_process_name(*pid))
        .collect();
    let mut camera_active: Vec<String> = camera_pids
        .keys()
        .map(|pid| get_process_name(*pid))
        .collect();

    mic_active.sort();
    mic_active.dedup();
    camera_active.sort();
    camera_active.dedup();

    let _ = tx.send(MicCameraStatus {
        mic_active,
        camera_active,
    });
}

fn scan_existing_device_fds(
    mic_pids: &mut HashMap<u32, usize>,
    camera_pids: &mut HashMap<u32, usize>,
) {
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return;
    };

    for proc_entry in proc_entries.flatten() {
        let pid_text = proc_entry.file_name().to_string_lossy().into_owned();
        if !pid_text.bytes().all(|byte| byte.is_ascii_digit()) {
            continue;
        }
        let Ok(pid) = pid_text.parse::<u32>() else {
            continue;
        };

        let fd_dir = format!("/proc/{pid}/fd");
        let Ok(fds) = fs::read_dir(fd_dir) else {
            continue;
        };

        for fd in fds.flatten() {
            let Ok(target) = fs::read_link(fd.path()) else {
                continue;
            };
            let target = target.to_string_lossy();

            if target.starts_with("/dev/snd/pcm") && target.ends_with('c') {
                *mic_pids.entry(pid).or_insert(0) += 1;
            }
            if target.starts_with("/dev/video") {
                *camera_pids.entry(pid).or_insert(0) += 1;
            }
        }
    }
}

pub fn start_security_monitor(tx: Sender<MicCameraStatus>) -> Result<(), Box<dyn std::error::Error>> {
    let (pw_tx, pw_rx) = mpsc::channel::<MicCameraStatus>();
    let (fan_tx, fan_rx) = mpsc::channel::<MicCameraStatus>();

    let _ = start_pw_monitor(pw_tx);

    match start_fanotify_monitor(fan_tx.clone()) {
        Ok(()) => {}
        Err(error) => {
            log_to_file(format!("fanotify unavailable; using procfs fallback: {error}"));
            start_procfs_fallback(fan_tx);
        }
    }

    thread::spawn(move || {
        let mut pw_context = MicCameraStatus {
            mic_active: Vec::new(),
            camera_active: Vec::new(),
        };
        let mut fan_context = MicCameraStatus {
            mic_active: Vec::new(),
            camera_active: Vec::new(),
        };
        let mut last_sent_status: Option<MicCameraStatus> = None;

        loop {
            while let Ok(update) = pw_rx.try_recv() {
                pw_context = update;
            }
            while let Ok(update) = fan_rx.try_recv() {
                fan_context = update;
            }

            let mut mic_active = Vec::new();
            for name in &fan_context.mic_active {
                let lower = name.to_lowercase();
                if lower == "pipewire" || lower == "wireplumber" {
                    mic_active.extend(pw_context.mic_active.clone());
                } else {
                    mic_active.push(format!("{name} (ALSA Bypass)"));
                }
            }

            mic_active.sort();
            mic_active.dedup();
            let mut camera_active = fan_context.camera_active.clone();
            camera_active.sort();
            camera_active.dedup();

            let current_status = MicCameraStatus {
                mic_active,
                camera_active,
            };

            if Some(&current_status) != last_sent_status.as_ref() {
                let _ = tx.send(current_status.clone());
                last_sent_status = Some(current_status);
            }

            thread::sleep(Duration::from_millis(100));
        }
    });

    Ok(())
}

fn start_procfs_fallback(tx: Sender<MicCameraStatus>) {
    thread::spawn(move || {
        let mut last_sent_status: Option<MicCameraStatus> = None;

        loop {
            let mut mic_pids = Vec::new();
            let mut camera_pids = Vec::new();

            if let Ok(entries) = fs::read_dir("/proc") {
                for entry in entries.flatten() {
                    let pid_text = entry.file_name().to_string_lossy().into_owned();
                    if !pid_text.bytes().all(|byte| byte.is_ascii_digit()) {
                        continue;
                    }
                    let Ok(pid) = pid_text.parse::<u32>() else {
                        continue;
                    };

                    if let Ok(fds) = fs::read_dir(format!("/proc/{pid}/fd")) {
                        for fd in fds.flatten() {
                            if let Ok(target) = fs::read_link(fd.path()) {
                                let target = target.to_string_lossy();
                                if target.starts_with("/dev/video") {
                                    camera_pids.push(pid);
                                }
                                if target.starts_with("/dev/snd/pcm") && target.ends_with('c') {
                                    mic_pids.push(pid);
                                }
                            }
                        }
                    }
                }
            }

            mic_pids.sort_unstable();
            mic_pids.dedup();
            camera_pids.sort_unstable();
            camera_pids.dedup();

            let mut mic_active: Vec<String> = mic_pids
                .into_iter()
                .map(|pid| {
                    let name = get_process_name(pid);
                    if name.to_lowercase() == "pipewire" || name.to_lowercase() == "wireplumber" {
                        name
                    } else {
                        format!("{name} (ALSA Bypass)")
                    }
                })
                .collect();
            let mut camera_active: Vec<String> = camera_pids
                .into_iter()
                .map(get_process_name)
                .collect();

            mic_active.sort();
            mic_active.dedup();
            camera_active.sort();
            camera_active.dedup();

            let current_status = MicCameraStatus {
                mic_active,
                camera_active,
            };

            if Some(&current_status) != last_sent_status.as_ref() {
                let _ = tx.send(current_status.clone());
                last_sent_status = Some(current_status);
            }

            thread::sleep(Duration::from_secs(2));
        }
    });
}

fn get_process_name(pid: u32) -> String {
    if let Ok(name) = fs::read_to_string(format!("/proc/{pid}/comm")) {
        let name = name.trim();
        if !name.is_empty() {
            return name.to_string();
        }
    }

    if let Ok(path) = fs::read_link(format!("/proc/{pid}/exe")) {
        if let Some(name) = path.file_name() {
            return name
                .to_string_lossy()
                .trim_end_matches(" (deleted)")
                .to_string();
        }
    }

    format!("PID {pid}")
}