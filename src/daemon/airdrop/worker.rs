//! Receive on a worker thread while GTK consumes typed transfer events.
use super::discovery::{list_receivers, Interface, Listed};
use super::radio::{self, Mode};
use owly_airdrop::driver::{
    mdns::Mdns,
    receiver::{Options, Receiver, ReceiverEvent},
    tls::Identity,
};
use owly_airdrop::proto::{
    mdns::{self, Service},
    receiver::Config,
};
use std::{
    io,
    net::{Ipv6Addr, SocketAddrV6},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};

pub enum Event {
    Ready {
        interface: String,
    },
    Offer(owly_airdrop::driver::receiver::Request),
    Peers(Result<Vec<Listed>, String>),
    Progress {
        id: u64,
        bytes: u64,
        total: Option<u64>,
    },
    Received {
        id: u64,
        paths: Vec<PathBuf>,
    },
    TransferFinished {
        id: u64,
        error: Option<String>,
    },
    Finished(std::result::Result<(), String>),
}

enum Command {
    Cancel(u64),
    Discover,
}

pub struct Worker {
    stopped: Arc<AtomicBool>,
    commands: tokio::sync::mpsc::UnboundedSender<Command>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Worker {
    pub fn start(
        concurrent: bool,
        name: String,
    ) -> io::Result<(Self, futures_channel::mpsc::UnboundedReceiver<Event>)> {
        let directory = gtk::glib::user_special_dir(gtk::glib::UserDirectory::Downloads)
            .ok_or_else(|| io::Error::other("XDG Downloads directory is unavailable"))?;
        std::fs::create_dir_all(&directory)?;
        let directory = std::fs::canonicalize(directory)?;
        let stopped = Arc::new(AtomicBool::new(false));
        let cancel = stopped.clone();
        let (commands, mut incoming_commands) = tokio::sync::mpsc::unbounded_channel();
        let (events, output) = futures_channel::mpsc::unbounded();
        let thread = std::thread::Builder::new()
            .name("airdrop-receive".into())
            .spawn(move || {
                let mode = if concurrent {
                    Mode::Concurrent
                } else {
                    Mode::Exclusive
                };
                let result = radio::run_session(
                    mode,
                    || cancel.load(Ordering::Relaxed),
                    |interface, radio, lease| {
                        let runtime = tokio::runtime::Builder::new_current_thread()
                            .enable_all()
                            .build()?;
                        runtime.block_on(receive(
                            interface,
                            name,
                            directory,
                            &events,
                            &mut incoming_commands,
                            &cancel,
                            (radio, lease),
                        ))?;
                        Ok(())
                    },
                );
                let _ = events.unbounded_send(Event::Finished(result.map_err(|e| e.to_string())));
            })?;
        Ok((
            Self {
                stopped,
                commands,
                thread: Some(thread),
            },
            output,
        ))
    }
    pub fn cancel(&self, id: u64) {
        let _ = self.commands.send(Command::Cancel(id));
    }
    pub fn discover(&self) -> io::Result<()> {
        self.commands
            .send(Command::Discover)
            .map_err(|_| io::Error::other("AirDrop worker is unavailable"))
    }

    pub fn stop(&self) {
        self.stopped.store(true, Ordering::Relaxed);
    }
    pub fn join(&mut self) {
        self.stop();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.join();
    }
}

async fn receive(
    interface: &str,
    name: String,
    directory: PathBuf,
    events: &futures_channel::mpsc::UnboundedSender<Event>,
    commands: &mut tokio::sync::mpsc::UnboundedReceiver<Command>,
    stopped: &AtomicBool,
    (radio, lease): (&zbus::Proxy<'_>, u64),
) -> io::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let index = nix::net::if_::if_nametoindex(interface).map_err(io::Error::other)?;
    let address = nix::ifaddrs::getifaddrs()?
        .filter(|a| a.interface_name == interface)
        .filter_map(|a| a.address?.as_sockaddr_in6().map(|s| s.ip()))
        .find(Ipv6Addr::is_unicast_link_local)
        .ok_or_else(|| io::Error::other("AWDL has no link-local address"))?;
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| gtk::glib::home_dir().join(".local/state"))
        .join("owly");
    let identity = Identity::load_or_generate(&state)?;
    let mut config = Config::new(name.clone());
    config.model_name = "Linux".into();
    let (receiver, mut input) = Receiver::bind(
        SocketAddrV6::new(address, 8771, 0, index),
        &identity,
        Options::new(config, directory),
    )
    .await?;
    let cancellations = receiver.cancellation_handle();
    let task = tokio::spawn(receiver.run());
    // Aborting and awaiting ensures sockets and staging guards are dropped before
    // releasing the radio, including mDNS startup failures.
    let result = async {
        let link: std::collections::HashMap<String, zbus::zvariant::OwnedValue> =
            radio.get_property("Link").await.map_err(io::Error::other)?;
        let announce = owlyd::api::LinkInfo::from_dict(&link)
            .ok_or_else(|| io::Error::other("Invalid radio link"))?
            .announce;
        let burst = announce.map(|a| mdns::Burst {
            count: a.count,
            interval: a.interval,
            pause: a.pause,
        });
        let mut tag = [0u8; 6];
        getrandom::fill(&mut tag).map_err(|e| io::Error::other(e.to_string()))?;
        let id = mdns::service_id(tag);
        let _registration = Mdns::new(index)
            .with_burst(burst)
            .register(Service {
                instance: id.clone(),
                host: format!("blueman-{id}"),
                port: 8771,
                addr: address,
                flags: 0x89,
            })
            .await?;
        let emit = |event| {
            events
                .unbounded_send(event)
                .map_err(|_| io::Error::other("AirDrop event consumer closed"))
        };
        emit(Event::Ready {
            interface: interface.to_owned(),
        })?;
        let mut tick = tokio::time::interval(Duration::from_millis(250));
        let health = watch_link(radio, lease);
        tokio::pin!(health);
        let mut discovery = tokio::task::JoinSet::new();
        loop {
            let event = tokio::select! {
                _ = tick.tick() => { if stopped.load(Ordering::Relaxed) { return Ok(()); } continue; }
                result = &mut health => return result,
                Some(command) = commands.recv() => {
                    match command {
                        Command::Cancel(id) => { let _ = cancellations.send(id); }
                        Command::Discover if discovery.is_empty() => {
                            let name = name.clone();
                            discovery.spawn(async move {
                                let mut tag = [0; 6];
                                getrandom::fill(&mut tag).map_err(|e| io::Error::other(e.to_string()))?;
                                let sender = owly_airdrop::driver::sender::Sender::new(
                                    owly_airdrop::proto::sender::Config::new(name, mdns::service_id(tag)),
                                )?;
                                list_receivers(&Interface { index, address }, &sender).await
                            });
                        }
                        Command::Discover => {}
                    }
                    continue;
                }
                Some(result) = discovery.join_next(), if !discovery.is_empty() => {
                    emit(Event::Peers(result.map_err(io::Error::other).and_then(|r| r)
                        .map_err(|e| e.to_string())))?;
                    continue;
                }
                event = input.recv() => event,
            };
            match event {
                Some(ReceiverEvent::Request(request)) => emit(Event::Offer(request))?,
                Some(ReceiverEvent::Progress { id, bytes, total }) => {
                    emit(Event::Progress { id, bytes, total })?
                }
                Some(ReceiverEvent::Received { id, paths }) => emit(Event::Received { id, paths })?,
                Some(ReceiverEvent::Failed { id, reason }) => emit(Event::TransferFinished {
                    id,
                    error: Some(reason),
                })?,
                Some(ReceiverEvent::Withdrawn { id } | ReceiverEvent::Urls { id, .. }) => {
                    emit(Event::TransferFinished { id, error: None })?
                }
                Some(ReceiverEvent::Discovered { .. }) => {}
                None => return Err(io::Error::other("AirDrop receiver ended unexpectedly")),
            }
        }
    }
    .await;
    task.abort();
    let _ = task.await;
    result
}

/// Yield during D-Bus calls so a slow radio reply cannot stall the receiver.
async fn watch_link(radio: &zbus::Proxy<'_>, lease: u64) -> io::Result<()> {
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
        tick.tick().await;
        let active: u64 = radio
            .get_property("Lease")
            .await
            .map_err(io::Error::other)?;
        let state: String = radio
            .get_property("State")
            .await
            .map_err(io::Error::other)?;
        if active != lease || state != "up" {
            return Err(io::Error::other("AirDrop radio service's AWDL link ended"));
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn generated_identity_has_matching_der_key() {
        use owly_airdrop::driver::tls::{self, Identity};
        let _ = rustls::crypto::ring::default_provider().install_default();
        let identity = Identity::generate().unwrap();
        tls::server_config(&identity).unwrap();
        tls::client_config(Some(&identity)).unwrap();
    }
}
