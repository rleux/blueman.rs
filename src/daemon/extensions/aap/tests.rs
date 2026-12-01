use super::*;

fn profiles() -> Vec<Rc<Profile>> {
    [
        include_str!("../../../../profiles/airpods.kdl"),
        include_str!("../../../../profiles/airpods-noise.kdl"),
        include_str!("../../../../profiles/airpods-adaptive.kdl"),
    ]
    .into_iter()
    .flat_map(|text| blueman_rs_profilec::parse(text).unwrap())
    .map(Rc::new)
    .collect()
}

fn headset(profile: Rc<Profile>, socket: Rc<Socket>) -> Rc<Headset> {
    Rc::new(Headset {
        state: RefCell::new(Rc::new(Session::new(profile))),
        owner: ":1.1".into(),
        address: "01:23:45:67:89:AB".into(),
        local: "00:11:22:33:44:55".into(),
        alive: Cell::new(true),
        ready: Cell::new(true),
        socket: RefCell::new(Some(socket)),
        pending: RefCell::default(),
    })
}

fn state(packet: &[u8]) -> Updates {
    let Some(Event::State(values)) = protocol::parse(packet) else {
        panic!("not a state packet: {packet:?}")
    };
    values
}

#[test]
fn validates_packets_and_keeps_unknown_batteries_unknown() {
    let packet = [
        4, 0, 4, 0, 4, 0, 3, 2, 1, 60, 2, 1, 4, 1, 40, 1, 1, 8, 1, 0, 4, 1,
    ];
    let session = Session::new(profiles().remove(0));
    session.apply(&state(&packet));
    assert_eq!(session.number("battery-right"), Some(60));
    assert_eq!(session.number("battery-left"), Some(40));
    assert_eq!(session.text("charging-left").as_deref(), Some("Charging"));
    assert_eq!(session.number("battery-case"), None);
    session.apply(&state(&[4, 0, 4, 0, 4, 0, 1, 4, 1, 0xff, 4, 1]));
    assert_eq!(session.number("battery-left"), None);
    session.apply(&state(&[4, 0, 4, 0, 4, 0, 1, 1, 1, 90, 5, 1]));
    assert_eq!(session.number("battery-headset"), Some(90));
    assert_eq!(
        session.text("charging-headset").as_deref(),
        Some("Charging paused")
    );
    for size in 0..packet.len() {
        assert!(protocol::parse(&packet[..size]).is_none());
    }
    let mut duplicate = packet;
    duplicate[12] = 2;
    assert!(protocol::parse(&duplicate).is_none());
    let mut extra = packet.to_vec();
    extra.push(0);
    assert!(protocol::parse(&extra).is_none());
    assert!(protocol::parse(&[4, 0, 4, 0, 9, 0, 13, 255, 0, 0, 0]).is_none());
    assert_eq!(
        state(&[4, 0, 4, 0, 9, 0, 13, 4, 0, 0, 0]),
        vec![("noise".into(), Some(Value::Number(4)))]
    );
    let mut metadata = vec![4, 0, 4, 0, 0x1d, 0, 0, 0, 0, 0, 0];
    metadata.extend_from_slice(b"AirPods Pro\0A3048\0Apple Inc.\0");
    assert_eq!(
        state(&metadata),
        vec![("model".into(), Some(Value::Text("A3048".into())))]
    );
    assert!(protocol::parse(&metadata[..15]).is_none());
    metadata[24] = b'X';
    assert!(protocol::parse(&metadata).is_none());
}

#[test]
fn selects_conservative_model_capabilities_without_gatt_matching() {
    let runtime = Extensions::new(profiles());
    let mut props =
        Properties::from([("UUIDs".into(), vec![UUID.to_ascii_uppercase()].to_variant())]);
    assert_eq!(runtime.profile(&props).unwrap().id, "airpods");
    assert!(!runtime.has_service(UUID));
    for (model, id, choices) in [
        ("A2083", "airpods-noise", 3),
        ("A3184", "airpods-noise", 3),
        ("A3048", "airpods-adaptive", 4),
        ("A9999", "airpods", 0),
    ] {
        props.insert("AapModel".into(), model.to_variant());
        let profile = runtime.profile(&props).unwrap();
        assert_eq!(profile.id, id);
        if choices == 0 {
            assert!(profile.controls.is_empty());
        } else {
            let Kind::Choice(options) = &profile.controls[0].kind else {
                panic!("noise control must be a choice")
            };
            assert_eq!(options.len(), choices);
            assert!(profile.controls[0].validate(&Value::Number(5)).is_err());
        }
    }
}

#[test]
fn seqpacket_handshake_confirmation_timeout_and_disconnect() {
    socket::check_address_layout();
    let context = glib::MainContext::default();
    context.block_on(async {
        // Unrelated messages cannot advance the handshake. State arriving between ACKs is retained.
        let (host, peer) = socket::pair();
        let peer_task = async {
            assert_eq!(peer.receive().await.unwrap(), protocol::HANDSHAKE);
            peer.send(&[4, 0, 4, 0, 9, 0, 13, 2, 0, 0, 0])
                .await
                .unwrap();
            assert!(timeout(peer.receive(), Duration::from_millis(30))
                .await
                .is_err());
            peer.send(&[1, 0, 4, 0]).await.unwrap();
            assert_eq!(peer.receive().await.unwrap(), protocol::FEATURES);
            peer.send(&[4, 0, 4, 0, 0x2b, 0]).await.unwrap();
            assert_eq!(peer.receive().await.unwrap(), protocol::NOTIFICATIONS);
        };
        let mut received = vec![];
        let initialization = async {
            initialize(&host, |e| received.push(e)).await.unwrap();
        };
        futures_lite::future::zip(initialization, peer_task).await;
        assert_eq!(
            received,
            vec![Event::State(vec![("noise".into(), Some(Value::Number(2)))])]
        );
        // No feature ACK: initialization still progresses after a bounded grace period.
        let (host, peer) = socket::pair();
        futures_lite::future::zip(
            async {
                initialize(&host, |_| {}).await.unwrap();
            },
            async {
                assert_eq!(peer.receive().await.unwrap(), protocol::HANDSHAKE);
                peer.send(&[1, 0, 4, 0]).await.unwrap();
                assert_eq!(peer.receive().await.unwrap(), protocol::FEATURES);
                assert_eq!(peer.receive().await.unwrap(), protocol::NOTIFICATIONS);
            },
        )
        .await;
        // The stale cache cannot confirm a write. Only a new event delivered by the reader can.
        let (host, peer) = socket::pair();
        let profile = profiles()
            .into_iter()
            .find(|p| p.id == "airpods-adaptive")
            .unwrap();
        let headset = headset(profile, host.clone());
        let session = headset.state();
        session.update("noise", Some(Value::Number(3)));
        futures_lite::future::zip(
            async {
                session
                    .set(headset.as_ref(), "noise", &Value::Number(3))
                    .await
                    .unwrap();
            },
            async {
                assert_eq!(
                    peer.receive().await.unwrap(),
                    [4, 0, 4, 0, 9, 0, 13, 3, 0, 0, 0]
                );
                assert!(headset.pending.borrow().is_some());
                let updates = state(&[4, 0, 4, 0, 9, 0, 13, 3, 0, 0, 0]);
                session.apply(&updates);
                headset
                    .pending
                    .borrow_mut()
                    .take()
                    .unwrap()
                    .sender
                    .send(updates)
                    .unwrap();
            },
        )
        .await;
        assert!(headset.pending.borrow().is_none());
        // Missing confirmation times out even if the cache already matches.
        assert!(headset
            .write_notified(&[1], &["noise".into()], Duration::from_millis(30))
            .await
            .is_err());
        assert!(headset.pending.borrow().is_none());
        assert_eq!(peer.receive().await.unwrap(), [1]);
        // A different fresh reported mode fails validation instead of assuming write success.
        futures_lite::future::zip(
            async {
                assert!(session
                    .set(headset.as_ref(), "noise", &Value::Number(2))
                    .await
                    .is_err());
            },
            async {
                peer.receive().await.unwrap();
                let updates = vec![("noise".into(), Some(Value::Number(1)))];
                session.apply(&updates);
                headset
                    .pending
                    .borrow_mut()
                    .take()
                    .unwrap()
                    .sender
                    .send(updates)
                    .unwrap();
            },
        )
        .await;
        // Shutdown wakes the outstanding read immediately and cancels confirmation waiters.
        futures_lite::future::zip(
            async {
                assert!(host.receive().await.is_err());
            },
            async {
                glib::timeout_future(Duration::from_millis(10)).await;
                headset.stop();
            },
        )
        .await;
        assert!(host.send(&[1]).await.is_err());
        assert!(!headset.ready.get());
        assert_eq!(headset.state().number("noise"), None);
        let (host, peer) = socket::pair();
        let next = super::tests::headset(headset.state().profile.clone(), host);
        next.state().update("battery-left", Some(Value::Number(40)));
        futures_lite::future::zip(
            async {
                assert!(next
                    .write_notified(&[9], &["noise".into()], Duration::from_secs(1))
                    .await
                    .is_err());
            },
            async {
                assert_eq!(peer.receive().await.unwrap(), [9]);
                next.stop();
            },
        )
        .await;
        assert!(next.pending.borrow().is_none());
        assert_eq!(next.state().number("battery-left"), None);
        let (host, peer) = socket::pair();
        peer.send(&vec![0; 4097]).await.unwrap();
        assert!(host
            .receive()
            .await
            .unwrap_err()
            .to_string()
            .contains("Oversized"));
        let (host, peer) = socket::pair();
        peer.close();
        assert!(
            timeout(initialize(&host, |_| {}), Duration::from_millis(100))
                .await
                .is_err()
        );
    });
}
