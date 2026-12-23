//! Outgoing AirDrop discovery and transfers on an owned worker thread.
use super::discovery::{find_receiver, same_name, Interface, Lease, Listed};
use owly_airdrop::{
    driver::sender::{Event as TransferEvent, Payload, Sender},
    proto::sender::{Config, Outcome},
};
use std::{io, path::PathBuf, time::Duration};

#[derive(Clone)]
pub enum Target {
    BluetoothName(String),
    Discovered(Listed),
}

impl Target {
    pub fn name(&self) -> &str {
        match self {
            Self::BluetoothName(name) => name,
            Self::Discovered(peer) => &peer.name,
        }
    }
}

pub enum Event {
    RecipientFound {
        name: String,
        address: std::net::SocketAddrV6,
    },
    Asking,
    Progress {
        bytes: u64,
        total: u64,
    },
    Finished(Result<Outcome, String>),
    Canceled,
}

pub struct Worker {
    cancel: tokio::sync::watch::Sender<bool>,
    confirmation: Option<tokio::sync::oneshot::Sender<bool>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn start(
        interface: String,
        local_name: String,
        peer: Target,
        files: Vec<PathBuf>,
    ) -> io::Result<(Self, futures_channel::mpsc::UnboundedReceiver<Event>)> {
        let (cancel, mut canceled) = tokio::sync::watch::channel(false);
        let (events, output) = futures_channel::mpsc::unbounded();
        let (confirmation, confirmed) = tokio::sync::oneshot::channel();
        let thread = std::thread::Builder::new()
            .name("airdrop-send".into())
            .spawn(move || {
                let run = || -> io::Result<Event> {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    runtime.block_on(async {
                        tokio::select! {
                            biased;
                            _ = canceled.changed() => Ok(Event::Canceled),
                            result = send(&interface, local_name, peer, files, &events, confirmed) =>
                                Ok(Event::Finished(result.map_err(|e| e.to_string()))),
                        }
                    })
                };
                let final_event =
                    run().unwrap_or_else(|error| Event::Finished(Err(error.to_string())));
                let _ = events.unbounded_send(final_event);
            })?;
        Ok((
            Self {
                cancel,
                confirmation: Some(confirmation),
                thread: Some(thread),
            },
            output,
        ))
    }

    pub fn confirm(&mut self, accepted: bool) {
        if let Some(reply) = self.confirmation.take() {
            let _ = reply.send(accepted);
        }
    }

    pub fn stop(&self) {
        let _ = self.cancel.send(true);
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

async fn send(
    interface: &str,
    local_name: String,
    peer: Target,
    files: Vec<PathBuf>,
    events: &futures_channel::mpsc::UnboundedSender<Event>,
    confirmation: tokio::sync::oneshot::Receiver<bool>,
) -> io::Result<Outcome> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let iface = Interface::lookup(interface)?;
    let payload = Payload::Files(
        files
            .into_iter()
            .map(std::fs::canonicalize)
            .collect::<io::Result<_>>()?,
    );
    let mut tag = [0u8; 6];
    getrandom::fill(&mut tag).map_err(|e| io::Error::other(e.to_string()))?;
    let sender = Sender::new(Config::new(
        local_name,
        owly_airdrop::proto::mdns::service_id(tag),
    ))?;
    let target = match peer {
        Target::BluetoothName(name) => {
            let lease = Lease::find(interface).await.map_err(io::Error::other)?;
            find_receiver(&iface, &sender, &lease, &name, Duration::from_secs(30)).await?
        }
        Target::Discovered(peer) => {
            let answer = tokio::time::timeout(Duration::from_secs(5), sender.discover(peer.addr))
                .await
                .map_err(|_| {
                    io::Error::new(
                        io::ErrorKind::TimedOut,
                        "The selected receiver stopped responding",
                    )
                })??;
            if !answer.is_some_and(|answer| same_name(&peer.name, &answer.computer_name)) {
                return Err(io::Error::other(
                    "The selected receiver changed. Find nearby AirDrop devices again.",
                ));
            }
            peer
        }
    };
    if !confirm_recipient(&target, events, confirmation).await {
        return Ok(Outcome::Declined);
    }
    let (progress, mut updates) = tokio::sync::mpsc::unbounded_channel();
    let transfer = sender.send(target.addr, &payload, target.flags, Some(progress));
    tokio::pin!(transfer);
    let outcome = loop {
        tokio::select! {
            result = &mut transfer => break result?,
            Some(update) = updates.recv() => {
                match update {
                    TransferEvent::Asking => { let _ = events.unbounded_send(Event::Asking); }
                    TransferEvent::Progress(p) => { let _ = events.unbounded_send(Event::Progress { bytes: p.sent, total: p.total }); }
                    TransferEvent::Preparing | TransferEvent::Accepted => {}
                }
            }
        }
    };
    Ok(outcome)
}

async fn confirm_recipient(
    peer: &Listed,
    events: &futures_channel::mpsc::UnboundedSender<Event>,
    confirmation: tokio::sync::oneshot::Receiver<bool>,
) -> bool {
    if events
        .unbounded_send(Event::RecipientFound {
            name: peer.name.clone(),
            address: peer.addr,
        })
        .is_err()
    {
        return false;
    }
    confirmation.await.unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipient_gate_requires_explicit_acceptance() {
        use futures_util::StreamExt;
        let peer = Listed {
            name: "Linux".into(),
            addr: "[fe80::1%1]:8771".parse().unwrap(),
            flags: 0,
        };
        for answer in [Some(true), Some(false), None] {
            futures_lite::future::block_on(async {
                let (events, mut output) = futures_channel::mpsc::unbounded();
                let (reply, confirmation) = tokio::sync::oneshot::channel();
                let mut gate = Box::pin(confirm_recipient(&peer, &events, confirmation));
                assert!(futures_lite::future::poll_once(gate.as_mut())
                    .await
                    .is_none());
                assert!(
                    matches!(output.next().await, Some(Event::RecipientFound { address, .. }) if address == peer.addr)
                );
                match answer {
                    Some(accepted) => reply.send(accepted).unwrap(),
                    None => drop(reply),
                }
                assert_eq!(gate.await, answer == Some(true));
            });
        }
    }

    #[test]
    fn worker_reports_discovery_setup_failure_and_joins() {
        use futures_util::StreamExt;
        let (mut worker, mut events) = Worker::start(
            "missing-awdl".into(),
            "Bluetooth host".into(),
            Target::BluetoothName("Test phone".into()),
            vec![PathBuf::from("test-file")],
        )
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let event = runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(5), events.next())
                .await
                .unwrap()
        });
        assert!(
            matches!(event, Some(Event::Finished(Err(message))) if message.contains("missing-awdl"))
        );
        worker.join();
        assert!(worker.thread.is_none());
    }
}
