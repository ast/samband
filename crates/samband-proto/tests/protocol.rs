use samband_proto::handshake::NO_PSK;
use samband_proto::record::{self, Call, CallOp, Media, Record, Report};
use samband_proto::{
    Error, Extensions, Flavor, Identity, InitHello, Initiator, RespHello, Responder, Session, media,
    wire,
};

const PSK: [u8; 32] = [0x42; 32];

fn init_hello() -> InitHello {
    InitHello {
        channel: 0x1111,
        timestamp_ms: 1_800_000_000_000,
        ext: Extensions {
            modes: Some(media::bitmap(&[media::C2_700C, media::C2_1300, media::OPUS])),
            features: Some(1),
            totp: Some(492_039),
            unknown: vec![],
        },
    }
}

fn resp_hello() -> RespHello {
    RespHello {
        channel: 0x2222,
        ext: Extensions { modes: Some(media::bitmap(&[media::C2_700C])), ..Default::default() },
    }
}

/// Complete a peer handshake; returns (initiator session, responder session).
fn pair() -> (Session, Session) {
    let alice = Identity::generate().unwrap();
    let bob = Identity::generate().unwrap();
    let (mut init, p1) =
        Initiator::start(Flavor::Peer, &alice, bob.public(), Some(&PSK), &init_hello()).unwrap();
    let (resp, hello) = Responder::read(Flavor::Peer, &bob, &p1).unwrap();
    assert_eq!(hello, init_hello());
    assert_eq!(resp.remote_static(), alice.public());
    let (bob_session, p2) = resp.respond(Some(&PSK), &resp_hello()).unwrap();
    let (alice_session, hello) = init.finish(&p2).unwrap();
    assert_eq!(hello, resp_hello());
    (alice_session, bob_session)
}

#[test]
fn handshake_and_transport() {
    let (mut a, mut b) = pair();
    assert_eq!(a.handshake_hash(), b.handshake_hash());
    assert_eq!((a.local_channel(), a.remote_channel()), (0x1111, 0x2222));
    assert_eq!((b.local_channel(), b.remote_channel()), (0x2222, 0x1111));

    let records = vec![
        Record::Ack { seq: 1 },
        Record::Media(Media {
            start: true,
            end: false,
            mode: media::C2_700C,
            timestamp: 0,
            frames: vec![7; 35],
        }),
    ];
    let plaintext = record::encode(&records).unwrap();
    let packet = a.seal(&plaintext).unwrap();
    assert_eq!(packet.len(), plaintext.len() + wire::TRANSPORT_OVERHEAD);
    assert_eq!(wire::channel(&packet).unwrap(), 0x2222);
    let opened = b.open(&packet).unwrap();
    assert_eq!(opened.counter, 0);
    assert_eq!(record::decode(&opened.plaintext).unwrap(), records);

    // Other direction uses the other key; an empty plaintext is a keepalive.
    let keepalive = b.seal(&[]).unwrap();
    assert_eq!(keepalive.len(), wire::TRANSPORT_OVERHEAD);
    assert_eq!(a.open(&keepalive).unwrap().plaintext, Vec::<u8>::new());
    // A packet is not valid in its own sending direction. (Counter 1, so the
    // replay check does not reject it first.)
    let reflected = b.seal(&[]).unwrap();
    assert_eq!(b.open(&reflected), Err(Error::Auth));
}

#[test]
fn replay_tamper_and_reordering() {
    let (mut a, mut b) = pair();
    let packets: Vec<Vec<u8>> = (0..5u8).map(|i| a.seal(&[i]).unwrap()).collect();

    for i in [2usize, 0, 4, 1, 3] {
        let opened = b.open(&packets[i]).unwrap();
        assert_eq!((opened.counter, opened.plaintext), (i as u64, vec![i as u8]));
    }
    assert_eq!(b.open(&packets[2]), Err(Error::Replay));

    let fresh = a.seal(b"x").unwrap();
    for i in 0..fresh.len() {
        let mut bad = fresh.clone();
        bad[i] ^= 0x10;
        match i {
            // Type nibble changed.
            0 => assert_eq!(b.open(&bad), Err(Error::PacketType(wire::TYPE_TRANSPORT ^ 1))),
            // The channel ID is routing information for relays and is not
            // authenticated; the packet stays valid. Checked below.
            1 | 2 => {}
            _ => assert_eq!(b.open(&bad), Err(Error::Auth), "byte {i}"),
        }
    }
    let mut flagged = fresh.clone();
    flagged[0] |= 1;
    assert_eq!(b.open(&flagged), Err(Error::ReservedFlags));

    let mut rerouted = fresh.clone();
    wire::set_channel(&mut rerouted, 0xabcd).unwrap();
    assert_eq!(b.open(&rerouted).unwrap().plaintext, b"x");
    // Failed attempts above must not have consumed the counter.
    assert_eq!(b.open(&fresh), Err(Error::Replay));
}

#[test]
fn counter_survives_16_bit_wrap_with_loss() {
    let (mut a, mut b) = pair();
    for n in 0..140_000u64 {
        let packet = a.seal(&[]).unwrap();
        // Drop a third of the packets, plus one burst of 20 000.
        if n % 3 == 0 || (60_000..80_000).contains(&n) {
            continue;
        }
        assert_eq!(b.open(&packet).unwrap().counter, n);
    }
    assert_eq!(b.highest_received(), Some(139_999));
}

#[test]
fn wrong_keys_fail() {
    let alice = Identity::generate().unwrap();
    let bob = Identity::generate().unwrap();
    let mallory = Identity::generate().unwrap();

    // Init encrypted to someone else's static key.
    let (_, p1) =
        Initiator::start(Flavor::Peer, &alice, mallory.public(), Some(&PSK), &init_hello()).unwrap();
    assert!(matches!(Responder::read(Flavor::Peer, &bob, &p1), Err(Error::Handshake(_))));

    // PSK mismatch is detected by the initiator on HS_RESP.
    let (mut init, p1) =
        Initiator::start(Flavor::Peer, &alice, bob.public(), Some(&PSK), &init_hello()).unwrap();
    let (resp, _) = Responder::read(Flavor::Peer, &bob, &p1).unwrap();
    let (_, p2) = resp.respond(Some(&NO_PSK), &resp_hello()).unwrap();
    assert!(matches!(init.finish(&p2), Err(Error::Handshake(_))));
    // ... and does not spoil the handshake: the genuine answer still works.
    let (resp, _) = Responder::read(Flavor::Peer, &bob, &p1).unwrap();
    let (_, good) = resp.respond(Some(&PSK), &resp_hello()).unwrap();
    init.finish(&good).unwrap();

    // Peer and relay flavors do not interoperate (different prologue).
    let (_, p1) = Initiator::start(Flavor::Relay, &alice, bob.public(), None, &init_hello()).unwrap();
    assert!(Responder::read(Flavor::Peer, &bob, &p1).is_err());
}

#[test]
fn relay_flavor_and_psk_rules() {
    let client = Identity::generate().unwrap();
    let relay = Identity::generate().unwrap();
    let hello = InitHello { channel: 5, timestamp_ms: 1, ext: Extensions::default() };

    assert!(matches!(
        Initiator::start(Flavor::Relay, &client, relay.public(), Some(&PSK), &hello),
        Err(Error::Psk)
    ));
    assert!(matches!(
        Initiator::start(Flavor::Peer, &client, relay.public(), None, &hello),
        Err(Error::Psk)
    ));

    let (mut init, p1) = Initiator::start(Flavor::Relay, &client, relay.public(), None, &hello).unwrap();
    let (resp, _) = Responder::read(Flavor::Relay, &relay, &p1).unwrap();
    let (mut r, p2) = resp.respond(None, &RespHello { channel: 9, ..Default::default() }).unwrap();
    let (mut c, _) = init.finish(&p2).unwrap();
    let packet = c.seal(b"register").unwrap();
    assert_eq!(r.open(&packet).unwrap().plaintext, b"register");
}

#[test]
fn extensions_unknown_and_critical() {
    let alice = Identity::generate().unwrap();
    let bob = Identity::generate().unwrap();
    let mut hello = init_hello();

    hello.ext.unknown = vec![(0x7f, vec![1, 2, 3])];
    let (_, p1) = Initiator::start(Flavor::Peer, &alice, bob.public(), Some(&PSK), &hello).unwrap();
    let (_, got) = Responder::read(Flavor::Peer, &bob, &p1).unwrap();
    assert_eq!(got, hello);

    hello.ext.unknown = vec![(0x81, vec![])];
    let (_, p1) = Initiator::start(Flavor::Peer, &alice, bob.public(), Some(&PSK), &hello).unwrap();
    assert!(matches!(
        Responder::read(Flavor::Peer, &bob, &p1),
        Err(Error::CriticalExtension(0x81))
    ));
}

#[test]
fn handshake_sizes_match_the_spec() {
    let alice = Identity::generate().unwrap();
    let bob = Identity::generate().unwrap();
    let bare_init = InitHello { channel: 1, timestamp_ms: 2, ext: Extensions::default() };
    let (mut init, p1) =
        Initiator::start(Flavor::Peer, &alice, bob.public(), Some(&PSK), &bare_init).unwrap();
    // header 3 + e 32 + encrypted s 48 + payload 11 + tag 16
    assert_eq!(p1.len(), 110);
    let (resp, _) = Responder::read(Flavor::Peer, &bob, &p1).unwrap();
    let (_, p2) = resp.respond(Some(&PSK), &RespHello { channel: 3, ..Default::default() }).unwrap();
    // header 3 + e 32 + payload 3 + tag 16
    assert_eq!(p2.len(), 54);
    assert_eq!(wire::channel(&p2).unwrap(), 1);
    init.finish(&p2).unwrap();
}

/// The published vectors in docs/test-vectors/v1.json are reproduced byte for
/// byte. Run with SAMBAND_WRITE_VECTORS=1 to regenerate the file after a
/// deliberate protocol change.
#[test]
fn test_vectors() {
    let seq = |start: u8| -> [u8; 32] { std::array::from_fn(|i| start.wrapping_add(i as u8)) };
    let (i_static, r_static, i_eph, r_eph, psk) =
        (seq(0x00), seq(0x20), seq(0x40), seq(0x60), seq(0x80));
    let alice = Identity::from_secret(i_static);
    let bob = Identity::from_secret(r_static);

    let (mut init, hs_init) = Initiator::start_deterministic(
        Flavor::Peer,
        &alice,
        bob.public(),
        Some(&psk),
        &init_hello(),
        &i_eph,
    )
    .unwrap();
    let (resp, _) = Responder::read_deterministic(Flavor::Peer, &bob, &hs_init, &r_eph).unwrap();
    let (mut b, hs_resp) = resp.respond(Some(&psk), &resp_hello()).unwrap();
    let (mut a, _) = init.finish(&hs_resp).unwrap();

    let frames = [[0x12u8, 0x34, 0x56, 0x70], [0x9a, 0xbc, 0xde, 0xf0], [0xff, 0x00, 0xff, 0x00]];
    let packed = media::pack_frames(28, &frames);
    let i2r_records = vec![Record::Media(Media {
        start: true,
        end: false,
        mode: media::C2_700C,
        timestamp: 0x0102,
        frames: packed.clone(),
    })];
    let r2i_records = vec![
        Record::Report(Report { expected: 100, received: 97, jitter_ms: 42, buffer_ms: 320 }),
        Record::Call(Call {
            seq: 1,
            op: CallOp::Mode { duplex: false, tfs: true, tfs_len: 39, tfs_interval_ms: 400 },
        }),
        Record::Ping { id: 0xbeef },
    ];
    let i2r_plain = record::encode(&i2r_records).unwrap();
    let r2i_plain = record::encode(&r2i_records).unwrap();
    let i2r_packet = a.seal(&i2r_plain).unwrap();
    let r2i_packet = b.seal(&r2i_plain).unwrap();
    assert_eq!(b.open(&i2r_packet).unwrap().plaintext, i2r_plain);
    assert_eq!(a.open(&r2i_packet).unwrap().plaintext, r2i_plain);

    let h = hex::encode::<&[u8]>;
    let vectors = serde_json::json!({
        "description": "Samband protocol v1 test vectors. All values are hex. See docs/PROTOCOL.md.",
        "peer_handshake": {
            "initiator_static_private": h(&i_static),
            "initiator_static_public": h(alice.public()),
            "responder_static_private": h(&r_static),
            "responder_static_public": h(bob.public()),
            "initiator_ephemeral_private": h(&i_eph),
            "responder_ephemeral_private": h(&r_eph),
            "psk": h(&psk),
            "init_hello": {
                "channel": "1111",
                "timestamp_ms": 1_800_000_000_000u64,
                "ext_modes": format!("{:08x}", init_hello().ext.modes.unwrap()),
                "ext_features": "00000001",
                "ext_totp": 492_039,
            },
            "resp_hello": {
                "channel": "2222",
                "ext_modes": format!("{:08x}", resp_hello().ext.modes.unwrap()),
            },
            "hs_init_packet": h(&hs_init),
            "hs_resp_packet": h(&hs_resp),
            "handshake_hash": h(a.handshake_hash()),
        },
        "transport": {
            "initiator_to_responder": {
                "counter": 0,
                "plaintext": h(&i2r_plain),
                "packet": h(&i2r_packet),
            },
            "responder_to_initiator": {
                "counter": 0,
                "plaintext": h(&r2i_plain),
                "packet": h(&r2i_packet),
            },
        },
        "frame_packing": {
            "frame_bits": 28,
            "frames": frames.iter().map(|f| h(f)).collect::<Vec<_>>(),
            "packed": h(&packed),
        },
    });
    let rendered = serde_json::to_string_pretty(&vectors).unwrap() + "\n";

    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/test-vectors/v1.json");
    if std::env::var_os("SAMBAND_WRITE_VECTORS").is_some() {
        std::fs::create_dir_all(std::path::Path::new(path).parent().unwrap()).unwrap();
        std::fs::write(path, &rendered).unwrap();
    }
    let published = std::fs::read_to_string(path).expect("docs/test-vectors/v1.json is missing");
    assert_eq!(published, rendered, "implementation no longer matches the published vectors");
}
