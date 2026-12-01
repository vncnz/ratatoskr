use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::Duration;

use crate::update::ResourceUpdate;
use crate::SystemStats;

pub struct SocketDispatcher;

impl SocketDispatcher {
    pub fn start(socket_path: &str, stats: Arc<Mutex<SystemStats>>) -> std::io::Result<mpsc::Sender<ResourceUpdate>> {
        let _ = fs::remove_file(socket_path);
        let listener = UnixListener::bind(socket_path)?;
        listener.set_nonblocking(true)?;

        let clients = Arc::new(Mutex::new(Vec::<UnixStream>::new()));
        let (tx, rx) = mpsc::channel::<ResourceUpdate>();

        let accept_clients = Arc::clone(&clients);
        let snapshot_stats = Arc::clone(&stats);
        thread::spawn(move || loop {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(true).ok();

                    let mut burst_ok = true;
                    if let Ok(snapshot) = snapshot_stats.lock() {
                        for update in ResourceUpdate::snapshot(&snapshot) {
                            if let Some(message) = update.to_socket_message() {
                                if stream.write_all(format!("{message}\n").as_bytes()).is_err() {
                                    burst_ok = false;
                                    break;
                                }
                            }
                        }
                    }

                    if burst_ok {
                        accept_clients.lock().unwrap().push(stream);
                    }
                }
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(100));
                }
                Err(error) => eprintln!("Socket accept error: {error}"),
            }
        });

        let send_clients = Arc::clone(&clients);
        thread::spawn(move || {
            for update in rx {
                let mut lock = send_clients.lock().unwrap();
                lock.retain_mut(|client| match update.to_socket_message() {
                    Some(message) => client.write_all(format!("{message}\n").as_bytes()).is_ok(),
                    None => true,
                });
            }
        });

        Ok(tx)
    }
}
