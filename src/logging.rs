use std::{
    fmt::Display,
    os::unix::net::UnixDatagram,
    sync::atomic::{AtomicBool, AtomicU8, Ordering},
};

pub static SYSLOG: AtomicBool = AtomicBool::new(false);
pub static LEVEL: AtomicU8 = AtomicU8::new(4);

pub fn write(level: u8, message: impl Display) {
    if level > LEVEL.load(Ordering::Relaxed) {
        return;
    }
    static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    let name = NAME.get_or_init(|| {
        std::env::args()
            .next()
            .and_then(|path| {
                std::path::Path::new(&path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| "blueman.rs".into())
    });
    if SYSLOG.load(Ordering::Relaxed) {
        let result = UnixDatagram::unbound().and_then(|socket| {
            socket.send_to(
                format!("<{}>{name}[{}]: {message}", 24 + level, std::process::id()).as_bytes(),
                "/dev/log",
            )
        });
        if result.is_ok() {
            return;
        }
    }
    eprintln!("{name}: {message}");
}
