# Samband Protocol, version 1 (draft)

Samband is a protocol for encrypted one-to-one voice calls over very narrow
links (from about 2 kbit/s). This document is the normative description. It is
meant to be sufficient for writing an interoperable client without reading the
reference implementation (`crates/samband-proto`).

The key words MUST, MUST NOT, SHOULD, SHOULD NOT and MAY are to be interpreted
as in RFC 2119.

**Status.** Version 1 is not frozen. Sections are marked:

| Mark        | Meaning |
|-------------|---------|
| *Stable*    | Implemented in the reference implementation and covered by the test vectors in `docs/test-vectors/v1.json`. |
| *Draft*     | Designed but not yet implemented; details may change. |

## 1. Overview

Two **clients** hold long-term X25519 key pairs and know each other's public
key. A call is a **session**: a Noise handshake (two packets) followed by
**transport packets** that carry **records** (voice frames, call control,
statistics). A **relay** is an untrusted server that helps clients find each
other and forwards packets when they cannot reach each other directly; it
never holds session keys.

Design constraints, in order: confidentiality and authentication with standard
primitives; minimal bytes per packet; tolerance of loss, reordering, delay of
seconds, and address changes; simple enough to reimplement.

All multi-byte integers are big-endian unless stated otherwise. Bit 7 is the
most significant bit of a byte.

## 2. Cryptographic primitives (*Stable*)

| Purpose          | Primitive |
|------------------|-----------|
| Key agreement    | X25519 (RFC 7748) |
| AEAD             | ChaCha20-Poly1305 (RFC 8439), 16-byte tag |
| Hash             | BLAKE2s (RFC 7693) |
| Handshake        | Noise Protocol Framework, revision 34 |

Two Noise protocols are used:

| Flavor | Noise protocol name                         | Prologue (ASCII)     | Between |
|--------|---------------------------------------------|----------------------|---------|
| Peer   | `Noise_IKpsk2_25519_ChaChaPoly_BLAKE2s`     | `samband v1 peer`    | two clients, end to end |
| Relay  | `Noise_IK_25519_ChaChaPoly_BLAKE2s`         | `samband v1 relay`   | client and relay |

In the Peer flavor the 32-byte PSK is the **pairing secret** shared by the two
contacts (section 9). Contacts without a pairing secret use 32 zero bytes.

## 3. Packet layout (*Stable*)

Every packet starts with one byte: the packet type in bits 7-4 and four
reserved flag bits in bits 3-0. Senders MUST set the flag bits to zero.
Receivers MUST drop packets with a non-zero flag bit or an unknown type.

| Type | Name       |
|------|------------|
| 1    | HS_INIT    |
| 2    | HS_RESP    |
| 3    | TRANSPORT  |

Bytes 1-2 of every packet are the **channel ID** chosen by the *receiver* of
the packet. It is used only to find the session a packet belongs to. It is not
authenticated. Between two clients directly it is the ID the receiver chose
in its hello; on a path through a relay it is the pipe ID the relay assigned
(section 8.1). Channel ID 0 is reserved for "not yet known".

```
HS_INIT     | 0x10 | channel = 0 (2) | Noise message 1          |
HS_RESP     | 0x20 | channel (2)     | Noise message 2          |
TRANSPORT   | 0x30 | channel (2)     | counter low (2) | ciphertext | tag (16) |
```

Over UDP, one datagram carries exactly one packet. The layout does not depend
on UDP; other bearers need only preserve packet boundaries.

## 4. Handshake (*Stable*)

### 4.1 Messages

The initiator knows the responder's static public key. Noise IK:

```
<- s
...
-> e, es, s, ss          HS_INIT, payload = init hello
<- e, ee, se, psk        HS_RESP, payload = resp hello   (Peer flavor)
<- e, ee, se             HS_RESP, payload = resp hello   (Relay flavor)
```

Sizes: HS_INIT is 99 bytes plus the hello payload (3 header, 32 `e`, 48
encrypted `s`, 16 payload tag); HS_RESP is 51 bytes plus the hello payload.
With hellos that carry no extensions they are 110 and 54 bytes.

The responder learns the initiator's static key from HS_INIT and only then
selects the PSK for that contact, before producing HS_RESP.

### 4.2 Hello payloads

```
init hello | version (1) = 1 | channel (2) | timestamp_ms (8) | extensions... |
resp hello | version (1) = 1 | channel (2) | extensions...                    |
```

- `version`: a receiver MUST abort the handshake if it does not support it.
- `channel`: the non-zero channel ID the sender of the hello wants to see in
  packets addressed to it for this session. HS_RESP carries the initiator's
  channel in its header.
- `timestamp_ms`: milliseconds since the Unix epoch at the initiator. A
  responder MUST remember the highest timestamp accepted from each static key
  and MUST silently drop an HS_INIT whose timestamp is not strictly greater.
  This defeats replay of recorded HS_INIT packets. No clock synchronisation
  is needed, only a clock that does not run backwards at the initiator.

### 4.3 Extensions

Extensions are a sequence of `type (1) | length (1) | value (length)`.
A receiver MUST abort the handshake on an unknown type with bit 7 set
("critical") and MUST ignore other unknown types. A trailing partial
extension is an error.

| Type | Name     | Value | Meaning |
|------|----------|-------|---------|
| 0x01 | MODES    | 4 bytes, bitmap | Bit *n* set: the sender can decode media mode *n* (section 7). |
| 0x02 | FEATURES | 4 bytes, bitmap | Optional features, section 4.4. |
| 0x03 | TOTP     | 4 bytes, integer | Call-in code, section 9.4. Init hello only. |

### 4.4 Feature bits

| Bit | Feature |
|-----|---------|
| 0   | Constant-rate transmission (section 6.5) is supported. |

### 4.5 Session keys

After HS_RESP both sides call Noise `Split()`, giving two 32-byte keys. The
first protects packets from initiator to responder, the second packets from
responder to initiator. The handshake hash `h` identifies the session.

A responder MUST NOT treat the initiator as present (for example, by alerting
the user to an incoming call) until it has successfully opened one transport
packet on the new session. The initiator SHOULD therefore send a transport
packet, possibly empty, immediately after processing HS_RESP.

### 4.6 Retransmission and rekeying

Handshake packets are retransmitted by the initiator with a fresh ephemeral
key and timestamp if no HS_RESP arrives. The retry interval SHOULD start at no
less than 2 s (links with multi-second round trips are a design target) and
back off.

Either side MAY start a new handshake at any time to replace the session
keys, with new channel IDs. Once it completes, both sides send on the new
session and SHOULD keep accepting packets on the old one for 10 s. A sender
MUST NOT use a counter value of 2^32 or more and SHOULD rekey every 10
minutes.

## 5. Transport packets (*Stable*)

### 5.1 Encryption

Each direction has a 64-bit packet counter starting at 0 and incremented by
one per packet sent. For a packet with counter `n`:

- nonce: 4 zero bytes followed by `n` as 8 bytes **little-endian** (the Noise
  ChaChaPoly nonce format);
- associated data: byte 0 of the packet (type and flags);
- the ciphertext and 16-byte tag follow the 5-byte header.

Only the low 16 bits of `n` are transmitted, big-endian, in bytes 3-4.

A transport packet therefore adds 21 bytes to its plaintext. An empty
plaintext is valid and serves as a keepalive.

### 5.2 Counter reconstruction

The receiver keeps `H`, the highest counter of any authenticated packet, and
sets `expected = H + 1` (0 if nothing has been received). Given the received
low bits `low`:

```
c = (expected with its low 16 bits replaced by low)
if   c + 0x8000 < expected:                    c = c + 0x10000
elif c > expected + 0x8000 and c >= 0x10000:   c = c - 0x10000
```

`c` is the candidate counter. If the candidate is wrong, authentication
fails and the packet is dropped, so more than 32767 consecutive lost packets
ends the session's usefulness; rekeying recovers.

### 5.3 Replay protection

The receiver MUST reject a packet whose counter has already been accepted or
is 128 or more below `H`, and MUST do so only on the basis of authenticated
packets: the window is updated after the tag verifies, never before.

## 6. Records (*Stable*, except where marked)

The plaintext of a transport packet is a sequence of zero or more records.

```
| F (1 bit) | kind (7 bits) | [length (1)] | body |
```

If `F` (bit 7 of the first byte) is 1, there is no length byte and the body
extends to the end of the plaintext. If `F` is 0, a one-byte body length
follows. A receiver MUST skip records of unknown kind and MUST tolerate
trailing bytes it does not understand in the body of a known record.

| Kind | Name   | Body |
|------|--------|------|
| 0    | PAD    | Any number of bytes, sent as zero, ignored. |
| 1    | MEDIA  | Section 6.1 |
| 2    | REPORT | Section 6.2 |
| 3    | CALL   | Section 6.3 |
| 4    | PING   | `id (2)` |
| 5    | PONG   | `id (2)`, `hold_ms (2)`: time between receiving the PING and sending this |
| 6    | ACK    | `seq (1)`: acknowledges the CALL record with that sequence number |
| 7-9  | SAS    | Reserved, section 9.3 |
| 16   | CONNECT | Client to relay only, section 8.1 |
| 17   | CONNECTED | Relay to client only, section 8.1 |
| 18   | UNAVAILABLE | Relay to client only, section 8.1 |

A receiver of PING SHOULD answer with PONG promptly. Round-trip time is the
time from PING to PONG minus `hold_ms`.

### 6.1 MEDIA

```
| S (1 bit) | E (1 bit) | mode (6 bits) | timestamp (2) | frames... |
```

- `S`: first packet of a talk burst. `E`: last packet of a talk burst.
- `mode`: media mode ID (section 7). The sender MAY change mode from one
  packet to the next, within the set the peer advertised in MODES. The two
  directions are independent.
- `timestamp`: media time of the first frame, in units of 20 ms, modulo 2^16.
  It advances with real time, including across silence, so the receiver can
  place frames in its playout buffer regardless of loss, dummy packets or
  interleaved control packets.
- `frames`: one or more frames laid out as the mode specifies.

A media-only packet costs 4 bytes beyond the frames (kind byte with `F` = 1,
plus the 3-byte header above).

### 6.2 REPORT

```
| expected (2) | received (2) | jitter_ms (2) | buffer_ms (2) |
```

Statistics about the transport packets the *sender of the report* received
since its previous report: how many counters elapsed, how many packets
arrived, the interarrival jitter estimate (RFC 3550 section 6.4.1, in
milliseconds), and the current playout buffer depth. Clients SHOULD send a
report about every 2 s during a call, combined with other records when
possible. Reports drive the peer's bitrate choice and let each side show
what the other side is experiencing.

### 6.3 CALL (*Draft*: operations may be extended)

```
| seq (1) | op (1) | arguments... |
```

CALL records are reliable: the sender repeats the record until it receives
ACK for `seq`, and uses a new `seq` for each new message. A receiver MUST
ACK every CALL record, including repeats and unknown operations, and MUST
act on a given `seq` only once.

| Op | Name    | Arguments | Meaning |
|----|---------|-----------|---------|
| 1  | RINGING | none | Callee is alerting the user. |
| 2  | ACCEPT  | none | Callee answered; media may flow. |
| 3  | REJECT  | `reason (1)` | Callee declined. |
| 4  | HANGUP  | `reason (1)` | Either side ends the call. |
| 5  | MODE    | `flags (1)`, `tfs_len (2)`, `tfs_interval_ms (2)` | Sender's transmission mode, below. |

MODE flags: bit 0 = duplex (0 means simplex), bit 1 = constant-rate
transmission. A MODE applies to the whole call: the receiver adopts both
settings for its own sending. The answering side sends MODE together with
ACCEPT; the caller sends its own MODE afterwards only to change something.
`tfs_len` and `tfs_interval_ms` describe the sender's own stream and are
informative. Reasons: 0 = normal, 1 = busy, 2 = declined, 3 = unsupported;
other values are reserved.

### 6.4 Simplex and duplex

In **duplex** both sides send media continuously. In **simplex**
(push-to-talk) a side sends media only while its user holds the floor, marks
the burst with `S` and `E`, and SHOULD NOT start a burst while it is
receiving one. Either side MAY switch by sending MODE; the receiver adopts
the same setting and acknowledges.

### 6.5 Constant-rate transmission (*Stable*)

With MODE bit 1 set, the sender commits to sending exactly one transport
packet every `tfs_interval_ms`, each with a plaintext of exactly `tfs_len`
bytes, whether or not it has media to send. Short plaintexts are completed
with a final PAD record; a packet with nothing to send contains only PAD.
Because record kinds are inside the ciphertext, an observer sees a constant
stream and cannot tell speech from silence or who holds the floor. This
holds for both directions, since a MODE sets both.

The fixed length has to leave room for control records beside the media
record. The reference implementation uses the media record in its length
form (5 bytes plus the frames) plus 12 bytes; control records that do not fit
wait for the next packet. The interval is the profile's packet interval. A
sender that changes profile sends a new MODE with the new values.

## 7. Media modes (*Stable*)

| ID | Codec        | Frame   | Layout |
|----|--------------|---------|--------|
| 1  | Codec2 3200  | 64 bits, 20 ms | fixed |
| 2  | Codec2 2400  | 48 bits, 20 ms | fixed |
| 3  | Codec2 1600  | 64 bits, 40 ms | fixed |
| 4  | Codec2 1400  | 56 bits, 40 ms | fixed |
| 5  | Codec2 1300  | 52 bits, 40 ms | fixed |
| 6  | Codec2 1200  | 48 bits, 40 ms | fixed |
| 7  | Codec2 700C  | 28 bits, 40 ms | fixed |
| 16 | Opus         | self-describing | one Opus packet |

**Fixed layout.** Frames are concatenated bit by bit, most significant bit
first, with no padding between frames; the final byte is completed with zero
bits. The frame count is `floor(8 * length / frame_bits)`. Codec2 audio is
8 kHz mono; frames are bit-exact as produced by the reference Codec2 library.

**Opus.** The `frames` field is exactly one Opus packet (RFC 6716), which may
contain several frames. Its total duration MUST be a multiple of 20 ms and at
most 120 ms. Senders SHOULD use constant bitrate, because packet sizes of
variable-bitrate speech leak information about what is said (RFC 6562).

Every client MUST be able to decode mode 7 and mode 16.

### 7.1 Bit budget (informative)

Per packet over IPv4/UDP: 28 (IP+UDP) + 5 (header) + 16 (tag) + 4 (media
record) = 53 bytes, 73 over IPv6. Bundling more frames per packet trades
delay for rate:

| Mode        | Frames per packet | Interval | Bytes on wire | Rate |
|-------------|-------------------|----------|---------------|------|
| Codec2 700C | 10                | 400 ms   | 53 + 35       | 1.76 kbit/s |
| Codec2 1300 | 10                | 400 ms   | 53 + 65       | 2.36 kbit/s |
| Codec2 3200 | 8                 | 160 ms   | 53 + 64       | 5.85 kbit/s |
| Opus 6k     | 120 ms packet     | 120 ms   | 53 + 90       | 9.5 kbit/s |
| Opus 12k    | 120 ms packet     | 120 ms   | 53 + 180      | 15.5 kbit/s |
| Opus 24k    | 40 ms packet      | 40 ms    | 53 + 120      | 34.6 kbit/s |

## 8. Relay

A relay has a static key pair and a UDP address. No single relay is required
for a call: relays are independent, share no state, and are interchangeable
(section 8.1). A contact address names the client and every way to reach it:

```
samband:<client public key>?n=<name>&d=<host[:port]>&r=<relay key>@<host[:port]>&s=<secret>
```

Keys are unpadded base32 (RFC 4648). All parameters are optional and `d` and
`r` may repeat:

- `d`: a direct address, where the client itself listens for HS_INIT (a
  station with a public address or forwarded port);
- `r`: a relay the client is registered with;
- `n`: what the station calls itself, a display hint that is not
  authenticated;
- `s`: a pairing secret (section 9.1). A string with `s` is a **pairing
  string** and must be handled as a secret.

Bytes other than letters, digits and `-._:[]` in names and hosts are
percent-encoded. Unknown parameters MUST be ignored. A client that listens
directly and is registered with a relay answers calls arriving either way.

**Default ports.** When an address omits the port, a relay is on UDP port
7919 and a client's direct listener on UDP port 7927 (the 1000th and 1001st
primes; neither is assigned by IANA). Any port may be used.

### 8.1 Operation (*Stable*)

**Registration.** A client opens a Relay-flavor session with the relay
(section 4; HS_INIT with channel ID 0). The relay learns the client's public
key from the handshake and MAY refuse keys that are not on its allow list, by
not answering. A client is *registered* while this session is alive. It keeps
it alive, and its NAT mapping open, by sending a PING record about every 25 s,
which the relay answers with PONG. A relay forgets a client it has not heard
from for 120 s. A client that gets no answers for 70 s registers again with a
new handshake; a new session from the same key replaces the old one.

**Opening a pipe.** To reach a registered client, the caller sends on its own
relay session:

```
CONNECT      | id (2) | target static public key (32) |
```

and repeats it every 2 s until answered. The relay answers each copy with the
same result:

```
CONNECTED    | id (2) | pipe (2) |
UNAVAILABLE  | id (2) | reason (1) |      reason 1 = not registered, 2 = busy
```

A **pipe** is a pair of channel IDs allocated by the relay, one per end,
unique on that relay and different from the channel IDs either end uses for
its own relay session. `pipe` is the caller's end.

**Forwarding.** When a packet of any type arrives whose channel ID is one end
of a pipe, and its source address is the registered address of that end's
client, the relay replaces the channel ID with the other end's and sends the
packet to the other client's registered address. Nothing else is changed, no
cryptography is involved and no bytes are added. Packets from any other
source address are dropped. A pipe unused for 120 s is removed.

**Using a pipe.** The caller sends its end-to-end HS_INIT, and every later
packet of that session, to the relay with the channel ID set to its pipe ID.
The callee receives them from the relay's address carrying *its* pipe ID. A
registered client that receives an HS_INIT from its relay on a channel ID
that is not its relay session's treats that ID as a new pipe, and answers and
continues the session on it. On a pipe, the channel IDs exchanged in the
end-to-end hellos are not used for addressing.

**Roaming.** The relay follows a client to whatever address its latest
authenticated relay-session packet came from, for the session and for all of
the client's pipes. A client whose address may have changed sends a PING on
its relay session at once.

**Direct path** (*Draft*). Peers MAY exchange address candidates in records
inside the end-to-end session, probe them with PING, and move media to a path
that answers.

### 8.2 Redundancy (*Draft*)

The design goal is that losing any one relay, before or during a call, costs
at most a few seconds.

- **Several relays at once.** A client SHOULD register with every relay in
  its own address (two or three are typical) and keep all registrations
  alive. An idle registration costs one 24-byte packet per 25 s.
- **Calling.** The caller sends the *same* HS_INIT packet to every `d`
  address and through every relay of the callee, staggered by a short delay
  on narrow links. The callee answers the first copy on the path it arrived
  by; the timestamp rule (4.2) makes it drop the others. No coordination
  between relays is needed.
- **Sessions are not tied to a path.** A session is identified by its keys
  and channel IDs, not by addresses. Each side sends on the path it last
  received an authenticated packet from, and MAY probe other paths (other
  relays, direct) with PING. When the active path goes quiet, the sender
  moves to the best path that still answers. Duplicates arriving over two
  paths are harmless because of the replay window (5.3), so a client on a
  link with spare capacity MAY send over two relays at once.
- **Relays keep no durable state.** A restarted relay has lost only its
  registrations. The relay answers each keepalive; a client that gets no
  answer registers again with a new handshake.
- **Keeping addresses fresh.** Peers exchange their current contact address
  inside the end-to-end session at each call, so a relay list changed on one
  side reaches the other without re-pairing.
- **Relay keys are pinned.** A relay is identified by its key, not its host
  name, so DNS (including several address records for one name) is a
  convenience and not trusted.

Because relays see only ciphertext, a client can use relays run by different
parties, including public ones, for redundancy without extending trust.

### 8.3 What the relay learns

The relay learns which keys register and which key calls which. It cannot
read or undetectably alter calls. The reference relay keeps all state in
memory and logs no keys unless asked to.

## 9. Authenticating contacts (*Draft*, except 9.1 and 9.4)

### 9.1 Pairing by exchanging strings (*Stable*)

One station creates a random 32-byte pairing secret and shows its pairing
string: its contact address with the secret as `s` (section 8), as text and
as a QR code. The other station takes it in and answers with its own address
and the same secret. Each side now has the other's key, the ways to reach it
and the shared secret, which becomes the PSK for all handshakes between them.

The strings should travel over a channel an attacker cannot read: in person,
or over something already trusted. Someone who reads a pairing string learns
the secret but no private key, so they still cannot impersonate either
station or read calls. What is lost is what the secret adds: protection of
recorded calls against a later break of X25519, and against a stolen station
key being used to impersonate the other side. A leaked string should be
replaced by pairing again. A string that was altered in transit is a
different matter: it can substitute the attacker's key, which is why the
channel must at least be one the attacker cannot change (section 9.3 covers
checking afterwards).

A client MAY expire a pairing after a set time (the reference implementation
defaults to 90 days) and refuse calls with that contact until the stations
pair again with a new secret. This is local policy and needs no protocol
support.

### 9.2 Pairing by short code

Both users enter the same one-time code. The clients run SPAKE2 (RFC 9382)
through a relay mailbox named by the public part of the code, confirm the
resulting key, and use it to exchange contact addresses and derive the
pairing secret. An attacker gets one guess per pairing attempt.

### 9.3 Short authentication string

For contacts whose keys came over an unauthenticated channel, the users can
compare a short string by voice. A plain hash of the session or of the keys
is not sufficient: with a short string, an active attacker can search for
keys that collide. The exchange therefore uses a commitment, with record
kinds 7-9:

1. A sends COMMIT = BLAKE2s(nonce_A), with a random 32-byte nonce_A.
2. B sends its random 32-byte nonce_B.
3. A reveals nonce_A; B checks it against the commitment.
4. Both display a string derived from BLAKE2s(`h` || nonce_A || nonce_B).

A man in the middle has to commit before seeing the other nonce and so
succeeds with probability 2^-n for an n-bit string, per attempt.

### 9.4 TOTP call-in code

(*Stable*.) A responder MAY require the TOTP extension in HS_INIT: the current
RFC 6238 code (HMAC-SHA-1, 30 s step, 6 digits, as authenticator apps and
tokens use by default) for a secret shared out of band and typically held on
a separate device from the caller's client. The code is carried as a 32-bit
integer and is encrypted to the responder's static key. A stolen client
device alone then cannot place an authenticated call.

The responder:

- SHOULD accept the codes of the current and the two adjacent time steps;
- MUST NOT accept a code whose time step is not later than that of the last
  code that led to an established session (section 4.5), so a code is good
  for one call, while retransmitted HS_INITs of one unanswered attempt, which
  carry the same code, still work;
- MUST NOT answer an HS_INIT with a missing, wrong or used code in any way;
- MUST limit failures (the reference implementation ignores all attempts
  after 5 failures within 5 minutes).

The caller cannot tell a refused code from an unreachable peer. That is
deliberate: any answer would help someone guessing.

## 10. Security considerations

- **What IK gives.** Mutual authentication by static keys, forward secrecy
  for transport data, and the initiator's identity encrypted to the
  responder. The responder's identity is never transmitted. A passive
  observer learns neither identity.
- **What it does not.** The HS_INIT payload and the initiator's identity are
  protected only by the responder's static key: someone who later obtains
  that key and has recorded the handshake learns who called and the hello
  contents (not the call). Someone holding a client's static key can
  impersonate *other* parties to that client unless a pairing secret is in
  use (key-compromise impersonation); the PSK closes this.
- **Pairing secret.** With a secret PSK, recorded calls stay confidential
  even against an attacker who can later break X25519.
- **Replay.** HS_INIT replay is stopped by the timestamp rule (4.2) and by
  requiring a transport packet before alerting (4.5); transport replay by
  the window (5.3).
- **Unauthenticated fields.** The channel ID can be altered in transit; the
  worst outcome is that the packet is dropped. The low counter bits are
  authenticated through the nonce.
- **Traffic analysis.** Without constant-rate transmission, packet timing
  and size reveal talk patterns and, with variable-bitrate codecs, some
  content. With it, they reveal only that a session exists and its rate.
  Nothing in version 1 hides that the traffic is Samband, or the endpoints'
  addresses from the network and the relay.
- **Tag length.** The full 16-byte tag is used at every bitrate; version 1
  defines no truncated-tag mode.

## 11. Test vectors

`docs/test-vectors/v1.json` contains a complete Peer handshake with fixed
keys, one transport packet in each direction, and a frame-packing example.
An implementation given the same static, ephemeral and pre-shared keys and
the same hello contents MUST produce identical packets.
