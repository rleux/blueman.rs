//! Outgoing AirDrop discovery and transfers on an owned worker thread.
use super::discovery::{find_receiver, list_receivers, Interface, Lease, Listed};
use owly_airdrop::{
    driver::sender::{Event as TransferEvent, Payload, Sender},
    proto::sender::{Config, Outcome},
};
use std::{io, path::PathBuf, time::Duration};

pub enum Event {
    Recipients(Vec<(String, std::net::SocketAddrV6)>),
    Asking,
    Progress { bytes: u64, total: u64 },
    Finished(Result<Outcome, String>),
    Canceled,
}

pub struct Worker {
    cancel: tokio::sync::watch::Sender<bool>,
    confirmation: Option<tokio::sync::oneshot::Sender<Option<usize>>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Worker {
    pub fn start(
        interface: String,
        local_name: String,
        peer: Option<String>,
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

    pub fn confirm(&mut self, selected: Option<usize>) {
        if let Some(reply) = self.confirmation.take() {
            let _ = reply.send(selected);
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
    peer: Option<String>,
    files: Vec<PathBuf>,
    events: &futures_channel::mpsc::UnboundedSender<Event>,
    confirmation: tokio::sync::oneshot::Receiver<Option<usize>>,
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
    let receivers = if let Some(peer) = peer {
        let lease = Lease::find(interface).await.map_err(io::Error::other)?;
        vec![find_receiver(&iface, &sender, &lease, &peer, Duration::from_secs(30)).await?]
    } else {
        list_receivers(&iface, &sender).await?
    };
    let Some(target) = choose_recipient(&receivers, events, confirmation).await else {
        return Ok(Outcome::Declined);
    };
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

async fn choose_recipient<'a>(
    receivers: &'a [Listed],
    events: &futures_channel::mpsc::UnboundedSender<Event>,
    confirmation: tokio::sync::oneshot::Receiver<Option<usize>>,
) -> Option<&'a Listed> {
    events
        .unbounded_send(Event::Recipients(
            receivers
                .iter()
                .map(|peer| (peer.name.clone(), peer.addr))
                .collect(),
        ))
        .ok()?;
    receivers.get(confirmation.await.ok()??)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipient_gate_requires_explicit_acceptance() {
        use futures_util::StreamExt;
        let receivers = [
            Listed {
                name: "Linux A".into(),
                addr: "[fe80::1%1]:8771".parse().unwrap(),
                flags: 0,
            },
            Listed {
                name: "Linux B".into(),
                addr: "[fe80::2%1]:8771".parse().unwrap(),
                flags: 0,
            },
        ];
        for answer in [Some(Some(1)), Some(Some(2)), Some(None), None] {
            futures_lite::future::block_on(async {
                let (events, mut output) = futures_channel::mpsc::unbounded();
                let (reply, confirmation) = tokio::sync::oneshot::channel();
                let mut gate = Box::pin(choose_recipient(&receivers, &events, confirmation));
                assert!(futures_lite::future::poll_once(gate.as_mut())
                    .await
                    .is_none());
                assert!(
                    matches!(output.next().await, Some(Event::Recipients(peers)) if peers.len() == 2)
                );
                match answer {
                    Some(selected) => reply.send(selected).unwrap(),
                    None => drop(reply),
                }
                assert_eq!(
                    gate.await.map(|p| p.name.as_str()),
                    if answer == Some(Some(1)) {
                        Some("Linux B")
                    } else {
                        None
                    }
                );
            });
        }
    }

    #[test]
    fn worker_reports_discovery_setup_failure_and_joins() {
        use futures_util::StreamExt;
        let (mut worker, mut events) = Worker::start(
            "missing-awdl".into(),
            "Bluetooth host".into(),
            Some("Test phone".into()),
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
