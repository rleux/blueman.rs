use super::classic_bluetooth;
use gtk::glib;
use std::{
    future::Future,
    io,
    os::fd::{AsRawFd, OwnedFd},
    time::Duration,
};

const IO_TIMEOUT: Duration = Duration::from_secs(8);

pub(super) async fn timeout<T>(
    duration: Duration,
    operation: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    futures_lite::future::race(operation, async {
        glib::timeout_future(duration).await;
        Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "Bluetooth request timed out",
        ))
    })
    .await
}

pub(super) async fn ready(socket: &OwnedFd, condition: glib::IOCondition) {
    let fd = socket.as_raw_fd();
    glib::SourceFuture::new(move |sender| {
        let mut sender = Some(sender);
        glib::source::unix_fd_source_new(
            fd,
            condition | glib::IOCondition::HUP | glib::IOCondition::ERR,
            None,
            glib::Priority::DEFAULT,
            move |_, _| {
                if let Some(sender) = sender.take() {
                    let _ = sender.send(());
                }
                glib::ControlFlow::Break
            },
        )
    })
    .await
}

pub(super) async fn connect(peer: &classic_bluetooth::Peer, psm: u16) -> io::Result<OwnedFd> {
    let (fd, connecting) = classic_bluetooth::connect(peer, psm)?;
    if connecting {
        timeout(Duration::from_secs(8), async {
            ready(&fd, glib::IOCondition::OUT).await;
            classic_bluetooth::finish_connect(&fd)
        })
        .await?;
    }
    classic_bluetooth::check_security(&fd)?;
    Ok(fd)
}

async fn packet_io(
    socket: &OwnedFd,
    condition: glib::IOCondition,
    size: usize,
    mut operation: impl FnMut() -> isize,
) -> io::Result<()> {
    loop {
        let length = operation();
        if length == size as isize {
            return Ok(());
        }
        if length == 0 && condition == glib::IOCondition::IN {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "The peer closed the Bluetooth connection",
            ));
        }
        if length >= 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Invalid Bluetooth packet length",
            ));
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => ready(socket, condition).await,
            _ => return Err(error),
        }
    }
}

pub(super) async fn send(socket: &OwnedFd, packet: &[u8]) -> io::Result<()> {
    timeout(
        IO_TIMEOUT,
        packet_io(socket, glib::IOCondition::OUT, packet.len(), || unsafe {
            libc::send(
                socket.as_raw_fd(),
                packet.as_ptr().cast(),
                packet.len(),
                libc::MSG_NOSIGNAL,
            )
        }),
    )
    .await
}

pub(super) async fn recv(socket: &OwnedFd, packet: &mut [u8]) -> io::Result<()> {
    packet_io(socket, glib::IOCondition::IN, packet.len(), || unsafe {
        libc::recv(
            socket.as_raw_fd(),
            packet.as_mut_ptr().cast(),
            packet.len(),
            libc::MSG_TRUNC,
        )
    })
    .await
}
