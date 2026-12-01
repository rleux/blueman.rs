mod daemon;
mod legacy;
mod logging;
mod sni;
mod tray;

fn main() {
    if let Err(error) = daemon::run() {
        logging::write(3, error);
        std::process::exit(1);
    }
}
