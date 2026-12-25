// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The iroh side: endpoints, framed messages, invite and join, and the
//! links between members' daemons.
//!
//! A frame is a 4-byte big-endian length and zlib-compressed JSON, on one
//! bidirectional QUIC stream per link, ALPN `clan-sync/2` (`clan-sync-join/2`
//! for joining). The v0.3 ALPNs (`clan-sync/1`) are answered only to be
//! refused with a message that says why.
//!
//! For tests on one machine without the internet, `CLANSYNC_LOCAL=1` turns
//! off address lookup (DNS, pkarr), port mapping, the wait for a relay and,
//! unless `CLANSYNC_RELAY_URL` names one, relays; `CLANSYNC_BIND=ip:port`
//! fixes the socket; `CLANSYNC_PEERS_FILE` lists `<endpoint id hex> <ip:port>`
//! lines, read again at each dial, to reach peers without address lookup.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

use iroh::endpoint::{presets, Connection, PortmapperConfig, RecvStream, SendStream, VarInt};
use iroh::{Endpoint, EndpointAddr, PublicKey, RelayMode, RelayUrl, SecretKey};
use iroh_tickets::endpoint::EndpointTicket;
use serde_json::{json, Value};
use tokio::time::timeout;

use super::daemon::{Ev, Sess, SESSION};
use super::gstate::{self, read_state, StateObj};
use super::{
    encode_ticket_ext, err, fail, fetch, invite_ref, join_code, join_proof, name_ok, need_name,
    preflight, pub_hex, ticket_fields, token_hex, unzlib, wall, zlib, Home, Res, ALPN, ALPN_JOIN,
    ALPN_JOIN_V03, ALPN_V03, MAX_FRAME,
};

pub fn runtime() -> Res<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn local_mode() -> bool {
    std::env::var("CLANSYNC_LOCAL")
        .map(|v| !v.is_empty() && v != "0")
        .unwrap_or(false)
}

/// An endpoint with this member's key, for one ALPN.
pub async fn bind(sk: &SecretKey, alpn: &[u8]) -> Res<Endpoint> {
    bind_alpns(sk, &[alpn]).await
}

/// An endpoint for several ALPNs: v0.5 also answers v0.3, to refuse it by name.
pub async fn bind_alpns(sk: &SecretKey, alpns: &[&[u8]]) -> Res<Endpoint> {
    let local = local_mode();
    let mut b = if local {
        Endpoint::builder(presets::Minimal)
            .relay_mode(RelayMode::Disabled)
            .portmapper_config(PortmapperConfig::Disabled)
    } else {
        Endpoint::builder(presets::N0)
    };
    let relays = std::env::var("CLANSYNC_RELAY_URL")
        .ok()
        .filter(|x| !x.trim().is_empty());
    if let Some(urls) = &relays {
        let urls: Vec<RelayUrl> = urls
            .split(',')
            .map(|u| u.trim().parse::<RelayUrl>())
            .collect::<Result<_, _>>()
            .map_err(|e| err(format!("CLANSYNC_RELAY_URL: {e}")))?;
        b = b.relay_mode(RelayMode::custom(urls));
    }
    if let Ok(addr) = std::env::var("CLANSYNC_BIND") {
        b = b
            .clear_ip_transports()
            .bind_addr(addr.as_str())
            .map_err(|e| err(format!("CLANSYNC_BIND: {e}")))?;
    }
    let ep = b
        .secret_key(sk.clone())
        .alpns(alpns.iter().map(|a| a.to_vec()).collect())
        .bind()
        .await
        .map_err(|e| err(format!("could not start networking: {e}")))?;
    if !local && timeout(Duration::from_secs(15), ep.online()).await.is_err() {
        println!("  (no relay reachable yet; continuing)");
    }
    Ok(ep)
}

/// This endpoint's address, as an invite ticket carries it. In local mode
/// it also names the bound sockets and the configured relay, even if that
/// relay is not reachable: an address with a relay URL keeps the joiner from
/// looking the endpoint up in DNS.
fn my_addr(ep: &Endpoint) -> EndpointAddr {
    let mut a = ep.addr();
    if local_mode() {
        for s in ep.bound_sockets() {
            let s = if s.ip().is_unspecified() {
                SocketAddr::new([127, 0, 0, 1].into(), s.port())
            } else {
                s
            };
            a = a.with_ip_addr(s);
        }
        if a.relay_urls().next().is_none() {
            let url = std::env::var("CLANSYNC_RELAY_URL").ok();
            if let Some(u) = url.and_then(|u| {
                u.split(',')
                    .next()
                    .and_then(|x| x.trim().parse::<RelayUrl>().ok())
            }) {
                a = a.with_relay_url(u);
            }
        }
    }
    a
}

/// Where to reach a member: its id, plus any hints from `CLANSYNC_PEERS_FILE`.
fn peer_addr(key: &PublicKey) -> EndpointAddr {
    let mut a = EndpointAddr::new(*key);
    let hex_id = hex::encode(key.as_bytes());
    if let Ok(path) = std::env::var("CLANSYNC_PEERS_FILE") {
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            let mut it = line.split_whitespace();
            if let (Some(id), Some(addr)) = (it.next(), it.next()) {
                if id == hex_id {
                    if let Ok(s) = addr.parse::<SocketAddr>() {
                        a = a.with_ip_addr(s);
                    }
                }
            }
        }
    }
    a
}

/// In local mode, also try loopback on the ports a ticket names.
fn with_loopback(mut a: EndpointAddr) -> EndpointAddr {
    if local_mode() {
        let ports: Vec<u16> = a.ip_addrs().map(|s| s.port()).collect();
        for p in ports {
            a = a.with_ip_addr(SocketAddr::new([127, 0, 0, 1].into(), p));
        }
    }
    a
}

fn key_hex(k: &PublicKey) -> String {
    hex::encode(k.as_bytes())
}

pub fn parse_key(h: &str) -> Option<PublicKey> {
    let b: [u8; 32] = hex::decode(h).ok()?.try_into().ok()?;
    PublicKey::from_bytes(&b).ok()
}

// ---------------------------------------------------------------- frames

pub async fn send_msg(s: &mut SendStream, obj: &Value) -> Res<()> {
    let b = zlib(serde_json::to_string(obj)?.as_bytes(), 6);
    if b.len() > MAX_FRAME {
        return fail("message too large");
    }
    let mut frame = (b.len() as u32).to_be_bytes().to_vec();
    frame.extend_from_slice(&b);
    s.write_all(&frame)
        .await
        .map_err(|e| err(format!("send: {e}")))?;
    Ok(())
}

pub async fn recv_msg(r: &mut RecvStream) -> Res<Value> {
    let mut n = [0u8; 4];
    r.read_exact(&mut n)
        .await
        .map_err(|e| err(format!("receive: {e}")))?;
    let n = u32::from_be_bytes(n) as usize;
    if n > MAX_FRAME {
        return fail("peer sent an oversized message");
    }
    let mut b = vec![0u8; n];
    r.read_exact(&mut b)
        .await
        .map_err(|e| err(format!("receive: {e}")))?;
    let m: Value = serde_json::from_slice(&unzlib(&b, 4 * MAX_FRAME)?)?;
    if !m.is_object() {
        return fail("bad message");
    }
    Ok(m)
}

// ---------------------------------------------------------------- invite and join

pub async fn cmd_invite(
    h: &Home,
    yes: bool,
    hours: f64,
    out: Option<std::path::PathBuf>,
) -> Res<()> {
    let sess: Sess = load_sess(h)?;
    match h.running() {
        Some(st) if st.get("v") == Some(&json!(2)) => {}
        _ => {
            return fail(
                "start clan sync run in this clone first: the invite asks it to add the new member",
            )
        }
    }
    // A key of its own: the daemon keeps this member's key and endpoint.
    let mut b = [0u8; 32];
    super::random(&mut b);
    let esk = SecretKey::from_bytes(&b);
    let ep = bind_alpns(&esk, &[ALPN_JOIN, ALPN_JOIN_V03]).await?;
    // The other half of the secret goes on GitHub: the ticket alone lets in
    // nobody who cannot read the repo.
    let iid = token_hex(4);
    let half = token_hex(16);
    let c = h.git.note(&json!({"clan_invite": half}), &[])?;
    super::push(&h.git, &[format!("{c}:{}", invite_ref(&iid))], &[]).map_err(|e| {
        err(format!(
            "could not put the invite on GitHub ({e}); try: clan sync status"
        ))
    })?;
    let hours = if hours.is_finite() && hours > 0.0 {
        hours.min(24.0 * 7.0)
    } else {
        1.0
    };
    let r = invite(
        h,
        &sess,
        &esk,
        &ep,
        yes,
        (&iid, &half),
        hours,
        out.as_deref(),
    )
    .await;
    ep.close().await;
    // the invite is used or over: take its half off GitHub
    let _ = h.git.run_ok(
        &["push", "-q", "origin", &format!(":{}", invite_ref(&iid))],
        &[0, 1, 128],
    );
    if let Some(o) = &out {
        let _ = std::fs::remove_file(o);
    }
    r
}

fn load_sess(h: &Home) -> Res<Sess> {
    if let Some(s) = h.load_as::<Sess>(SESSION) {
        return Ok(s);
    }
    if h.load("session.json").is_some() {
        return fail(V03_HERE);
    }
    fail("no session here; run clan sync create or join first")
}

/// Said when a clone or ticket belongs to a v0.3 session.
pub const V03_HERE: &str = "this clone is in a clan sync v0.3 session (Python clansync, or clan before protocol v0.5); this clan speaks v0.5 and cannot run it. Use clansync for that session, or leave it (clansync leave) and start or join a v0.5 one";

enum Step {
    Retry(String),
    Fatal(anyhow::Error),
}

fn retry<E: std::fmt::Display>(e: E) -> Step {
    Step::Retry(e.to_string())
}

fn fatal(e: anyhow::Error) -> Step {
    Step::Fatal(e)
}

async fn within<T, E: std::fmt::Display>(
    secs: u64,
    f: impl std::future::Future<Output = Result<T, E>>,
) -> Result<T, Step> {
    match timeout(Duration::from_secs(secs), f).await {
        Err(_) => Err(Step::Retry("TimeoutError".into())),
        Ok(r) => r.map_err(retry),
    }
}

#[allow(clippy::too_many_arguments)]
async fn invite(
    h: &Home,
    sess: &Sess,
    sk: &SecretKey,
    ep: &Endpoint,
    yes: bool,
    (iid, half): (&str, &str),
    hours: f64,
    out: Option<&std::path::Path>,
) -> Res<()> {
    let own = token_hex(16);
    let secret = format!("{own}{half}");
    let ends = wall() + hours * 3600.0;
    let ep_ticket = EndpointTicket::new(my_addr(ep)).to_string();
    let repo = h.git.config("remote.origin.url");
    let ticket = encode_ticket_ext(
        &ep_ticket,
        &own,
        &sess.id,
        Some(gstate::PROTO),
        &json!({"r": repo, "i": iid}),
    );
    if let Some(o) = out {
        let body = json!({"ticket": ticket, "pid": std::process::id(), "until": ends});
        std::fs::write(o, serde_json::to_vec(&body)?)?;
    }
    let span = if hours == 1.0 {
        "the next hour".to_string()
    } else {
        format!("{hours} hours")
    };
    println!("Send this ticket to ONE person, privately. It works once, for {span}, for someone who can read this repo on GitHub, while this stays open:\n");
    println!("  {ticket}\n\nWaiting for them to join ...");
    while wall() < ends {
        let left = Duration::from_secs_f64((ends - wall()).max(0.0));
        let Ok(Some(inc)) = timeout(left, ep.accept()).await else {
            break;
        };
        match one_join(h, sk, &secret, inc, yes).await {
            Ok(true) => return Ok(()),
            Ok(false) => {}
            Err(Step::Retry(e)) => println!("  a join attempt failed ({e}); still waiting"),
            Err(Step::Fatal(e)) => return Err(e),
        }
    }
    fail("nobody joined; run clan sync invite again")
}

async fn one_join(
    h: &Home,
    sk: &SecretKey,
    secret: &str,
    inc: iroh::endpoint::Incoming,
    yes: bool,
) -> Result<bool, Step> {
    let accepting = inc.accept().map_err(retry)?;
    let conn: Connection = within(20, accepting).await?;
    if conn.alpn() != ALPN_JOIN {
        println!("  refused a join from clansync v0.3 (Python): this session runs clan sync v0.5");
        conn.close(VarInt::from_u32(2), V03_THERE.as_bytes());
        return Ok(false);
    }
    let (mut send, mut recv) = within(20, conn.accept_bi()).await?;
    let m = within(20, recv_msg(&mut recv)).await?;
    let key = key_hex(&conn.remote_id());
    let proof = m.get("proof").and_then(Value::as_str).unwrap_or("");
    if !constant_eq(proof.as_bytes(), join_proof(secret, &key).as_bytes()) {
        println!("  refused a connection with a wrong ticket");
        conn.close(VarInt::from_u32(1), b"bad ticket");
        return Ok(false);
    }
    let name = m
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if !name_ok(&name) {
        conn.close(VarInt::from_u32(1), b"bad name");
        return Ok(false);
    }
    let nonce = token_hex(16);
    send_msg(&mut send, &json!({ "nonce": nonce, "v": gstate::PROTO }))
        .await
        .map_err(retry)?;
    let code = join_code(&pub_hex(sk), &key, &nonce);
    println!("\n'{name}' wants to join. Ask them, by voice, for the code on their screen.\nIt must be:  {code}");
    let answer = if yes {
        "y".to_string()
    } else {
        tokio::task::spawn_blocking(|| {
            use std::io::Write;
            print!("Does it match? [y/N] ");
            let _ = std::io::stdout().flush();
            let mut l = String::new();
            let _ = std::io::stdin().read_line(&mut l);
            l
        })
        .await
        .unwrap_or_default()
    };
    if answer.trim().to_lowercase() != "y" {
        conn.close(VarInt::from_u32(1), b"not approved");
        return Err(fatal(err("not approved; the ticket is now void")));
    }
    println!("Adding '{name}' (the leader writes the new member list to GitHub) ...");
    let req = json!({"cmd": "member_add", "name": name, "key": key, "wait_secs": 150});
    let h2 = Home {
        git: h.git.clone(),
        dir: h.dir.clone(),
    };
    let out = tokio::task::spawn_blocking(move || super::ask_value(&h2, req, 170.0))
        .await
        .map_err(|e| fatal(err(e.to_string())))?;
    let out = match out {
        Ok(v) => v,
        Err(e) => {
            conn.close(VarInt::from_u32(1), b"could not add");
            return Err(fatal(e));
        }
    };
    let rs: Value =
        serde_json::from_str(out.as_str().unwrap_or("")).map_err(|e| fatal(err(e.to_string())))?;
    send_msg(
        &mut send,
        &json!({"v": gstate::PROTO, "rev": rs["rev"], "s": rs["s"]}),
    )
    .await
    .map_err(retry)?;
    let _ = timeout(Duration::from_secs(15), recv_msg(&mut recv)).await;
    println!("'{name}' is in. They run: clan sync run");
    Ok(true)
}

/// Said to a v0.3 (Python) clansync that tries to join a v0.5 session.
pub const V03_THERE: &str =
    "this session runs clan sync v0.5 (protocol 2): join it with clan sync join, not clansync";

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub async fn cmd_join(h: &Home, ticket: &str, name: &str) -> Res<()> {
    let git = &h.git;
    let name = need_name(name)?;
    let branch = preflight(git)?;
    if h.load("session.json").is_some() {
        return fail(V03_HERE);
    }
    if h.load(SESSION).is_some() {
        return fail("this clone is already in a session (clan sync leave)");
    }
    let fields = ticket_fields(ticket)?;
    let (ep_t, mut k, id, v) = super::decode_ticket(ticket)?;
    // the other half of the secret, from GitHub: proves this clone can read the repo
    if let Some(i) = fields.get("i").and_then(Value::as_str) {
        if !i.chars().all(|c| c.is_ascii_hexdigit()) {
            return fail("that ticket is damaged; copy all of it");
        }
        let local = format!("{}invite/{i}", super::LOCAL);
        let (code, _) = git.run_ok(
            &[
                "fetch",
                "-q",
                "--no-tags",
                "--no-write-fetch-head",
                "origin",
                &format!("+{}:{local}", invite_ref(i)),
            ],
            &[0, 1, 128],
        )?;
        let half = (code == 0)
            .then(|| git.rev(&local))
            .flatten()
            .and_then(|r| git.read_note(&r))
            .and_then(|n| {
                n.get("clan_invite")
                    .and_then(Value::as_str)
                    .map(String::from)
            });
        let _ = git.run_ok(&["update-ref", "-d", &local], &[0, 1]);
        let Some(half) = half else {
            return fail("that invite is not on GitHub: it was used, it ran out, or this clone cannot read the repo. try: ask for a new one (clan start prints it)");
        };
        k.push_str(&half);
    }
    if v != Some(gstate::PROTO) {
        return fail("that ticket is for a clan sync v0.3 session (Python clansync, or clan before protocol v0.5). This clan speaks v0.5 and cannot join it: join with clansync, or ask for an invite to a v0.5 session");
    }
    let addr = ep_t
        .parse::<EndpointTicket>()
        .map_err(|_| err("that ticket is damaged; copy all of it"))?
        .endpoint_addr()
        .clone();
    let addr = with_loopback(addr);
    let sk = h.key()?;
    let ep = bind(&sk, ALPN_JOIN).await?;
    let r = join(h, &ep, &sk, addr, &k, &id, &name, &branch).await;
    ep.close().await;
    r
}

#[allow(clippy::too_many_arguments)]
async fn join(
    h: &Home,
    ep: &Endpoint,
    sk: &SecretKey,
    addr: EndpointAddr,
    k: &str,
    id: &str,
    name: &str,
    branch: &str,
) -> Res<()> {
    println!("Connecting ...");
    let me = pub_hex(sk);
    let talk = async {
        let conn = timeout(Duration::from_secs(45), ep.connect(addr, ALPN_JOIN))
            .await
            .map_err(|_| err("TimeoutError"))?
            .map_err(|e| err(format!("{e}")))?;
        let (mut send, mut recv) = conn.open_bi().await.map_err(|e| err(format!("{e}")))?;
        send_msg(
            &mut send,
            &json!({"name": name, "proof": join_proof(k, &me), "v": gstate::PROTO}),
        )
        .await?;
        let m = timeout(Duration::from_secs(45), recv_msg(&mut recv))
            .await
            .map_err(|_| err("TimeoutError"))??;
        let inviter = key_hex(&conn.remote_id());
        let nonce = m
            .get("nonce")
            .and_then(Value::as_str)
            .ok_or_else(|| err("no nonce"))?;
        // run by clan join: the invite was made to let in whoever can read
        // the repo and holds the ticket, so nobody approves by hand
        let up = std::env::var_os("CLAN_UP").is_some();
        if up {
            println!(
                "Joining (check code {}) ...",
                join_code(&inviter, &me, nonce)
            );
        } else {
            println!(
                "\nRead this code to the person who invited you:  {}\nWaiting for approval ...",
                join_code(&inviter, &me, nonce)
            );
        }
        let m = timeout(Duration::from_secs(600), recv_msg(&mut recv))
            .await
            .map_err(|_| err("TimeoutError"))??;
        Ok::<_, anyhow::Error>((conn, send, m))
    };
    let (_conn, mut send, m) = talk.await.map_err(|e| {
        err(format!(
            "could not join ({e}). Is \"clan sync invite\" still open on the other side? Was the name taken?"
        ))
    })?;
    let s: StateObj = serde_json::from_value(m.get("s").cloned().unwrap_or(Value::Null))
        .map_err(|_| err("the reply was not a valid membership"))?;
    let rev = m
        .get("rev")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if s.clan_sync != gstate::PROTO
        || s.id != id
        || !s.members.iter().any(|(n, k)| n == name && *k == me)
        || !s.signed_by_one_of(&s.keys())
    {
        return fail("the reply was not a valid membership");
    }
    if s.branch != branch {
        return fail(format!(
            "check out branch '{}' first, then ask for a new invite",
            s.branch
        ));
    }
    // the state must be on GitHub, as the reply says
    let mut found = false;
    for _ in 0..10 {
        fetch(&h.git, branch)?;
        if read_state(&h.git, &rev).is_some_and(|(x, _)| x == s) {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
    if !found {
        return fail("the new member list is not on GitHub; ask for a new invite");
    }
    fresh_clone_state(h)?;
    h.save(
        SESSION,
        &Sess {
            v: gstate::PROTO,
            me: name.into(),
            id: s.id.clone(),
            branch: s.branch.clone(),
            budget: s.budget,
            genesis: s.genesis.clone(),
            rev,
        },
    )?;
    let _ = send_msg(&mut send, &json!({"ok": true})).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let names: Vec<&str> = s.members.iter().map(|x| x.0.as_str()).collect();
    if std::env::var_os("CLAN_UP").is_some() {
        println!("You are in, with: {}.", names.join(", "));
    } else {
        println!(
            "You are in, with: {}.\nNext: clan sync run",
            names.join(", ")
        );
    }
    Ok(())
}

/// A clone that starts or joins a session starts with no fence and no log.
pub fn fresh_clone_state(h: &Home) -> Res<()> {
    let _ = std::fs::remove_file(h.path(super::daemon::FENCE));
    h.git
        .run_ok(&["update-ref", "-d", gstate::L_LOG], &[0, 1])?;
    Ok(())
}

// ---------------------------------------------------------------- links between daemons

/// What the network tasks share with the daemon.
pub struct Shared {
    pub me: String,
    /// name -> key, kept current by the daemon.
    pub members: RwLock<Vec<(String, String)>>,
    /// The live link to each member: (link id, connection).
    pub linked: Mutex<HashMap<String, (u64, Connection)>>,
    pub stop: AtomicBool,
    pub next_id: AtomicU64,
    pub ev: std::sync::mpsc::Sender<Ev>,
}

impl Shared {
    fn name_of(&self, key: &str) -> Option<String> {
        self.members
            .read()
            .ok()?
            .iter()
            .find(|(n, k)| k == key && *n != self.me)
            .map(|x| x.0.clone())
    }

    fn key_of(&self, name: &str) -> Option<String> {
        self.members
            .read()
            .ok()?
            .iter()
            .find(|(n, _)| n == name)
            .map(|x| x.1.clone())
    }

    fn send(&self, e: Ev) {
        let _ = self.ev.send(e);
    }
}

pub async fn accept_loop(ep: Endpoint, sh: Arc<Shared>) {
    while !sh.stop.load(Ordering::Relaxed) {
        let Some(inc) = ep.accept().await else {
            return;
        };
        let sh = sh.clone();
        tokio::spawn(async move {
            let r = async {
                let accepting = inc.accept().ok()?;
                let conn = timeout(Duration::from_secs(20), accepting)
                    .await
                    .ok()?
                    .ok()?;
                if conn.alpn() == ALPN_V03 {
                    sh.send(Ev::V03(key_hex(&conn.remote_id())));
                    conn.close(VarInt::from_u32(2), V03_THERE.as_bytes());
                    return None;
                }
                let Some(name) = sh.name_of(&key_hex(&conn.remote_id())) else {
                    sh.send(Ev::PollSoon); // maybe a member I have not heard of yet
                    conn.close(VarInt::from_u32(1), b"not a member");
                    return None;
                };
                let (send, recv) = timeout(Duration::from_secs(20), conn.accept_bi())
                    .await
                    .ok()?
                    .ok()?;
                Some((conn, send, recv, name))
            }
            .await;
            if let Some((conn, send, recv, name)) = r {
                serve_link(sh, conn, send, recv, name).await;
            }
        });
    }
}

pub async fn dial_loop(ep: Endpoint, sh: Arc<Shared>, name: String) {
    let mut back = 1.0f64;
    while !sh.stop.load(Ordering::Relaxed) {
        let Some(key) = sh.key_of(&name) else {
            return;
        };
        let linked = sh
            .linked
            .lock()
            .map(|l| l.contains_key(&name))
            .unwrap_or(false);
        if !linked {
            let r = async {
                let k = parse_key(&key)?;
                let conn = timeout(Duration::from_secs(20), ep.connect(peer_addr(&k), ALPN))
                    .await
                    .ok()?
                    .ok()?;
                let (send, recv) = conn.open_bi().await.ok()?;
                Some((conn, send, recv))
            }
            .await;
            match r {
                Some((conn, send, recv)) => {
                    back = 1.0;
                    serve_link(sh.clone(), conn, send, recv, name.clone()).await;
                }
                // short: a member that restarts is back within seconds
                None => back = (back * 2.0).min(5.0),
            }
        }
        let mut j = [0u8; 1];
        super::random(&mut j);
        let jitter = 0.7 + 0.6 * f64::from(j[0] % 100) / 100.0;
        tokio::time::sleep(Duration::from_secs_f64(back * jitter)).await;
    }
}

async fn serve_link(
    sh: Arc<Shared>,
    conn: Connection,
    mut send: SendStream,
    mut recv: RecvStream,
    name: String,
) {
    let id = sh.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    if let Ok(mut l) = sh.linked.lock() {
        if let Some((_, old)) = l.insert(name.clone(), (id, conn.clone())) {
            old.close(VarInt::from_u32(0), b"replaced");
        }
    }
    let (tx, mut rx) = tokio::sync::mpsc::channel::<Value>(2000);
    sh.send(Ev::LinkUp {
        name: name.clone(),
        id,
        tx,
        conn: conn.clone(),
    });
    let writer = async {
        while let Some(m) = rx.recv().await {
            if send_msg(&mut send, &m).await.is_err() {
                break;
            }
        }
    };
    let reader = async {
        while let Ok(m) = recv_msg(&mut recv).await {
            sh.send(Ev::Msg {
                name: name.clone(),
                m,
            });
        }
    };
    tokio::select! {
        _ = writer => {}
        _ = reader => {}
    }
    conn.close(VarInt::from_u32(0), b"bye");
    let mine = sh.linked.lock().map(|mut l| {
        if l.get(&name).map(|x| x.0) == Some(id) {
            l.remove(&name);
            true
        } else {
            false
        }
    });
    if mine.unwrap_or(false) {
        sh.send(Ev::LinkDown { name, id });
    }
}

/// "direct, 3 ms round trip", "relayed, ..." or "connected".
pub fn route(conn: &Connection) -> String {
    let paths = conn.paths();
    let sel = paths.iter().find(|p| p.is_selected());
    match sel {
        Some(p) => format!(
            "{}, {} ms round trip",
            if p.is_relay() { "relayed" } else { "direct" },
            p.rtt().as_millis()
        ),
        None => "connected".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip_over_a_quic_stream() {
        std::env::set_var("CLANSYNC_LOCAL", "1");
        let a = bind(&SecretKey::from_bytes(&[9u8; 32]), ALPN)
            .await
            .unwrap();
        let b = bind(&SecretKey::from_bytes(&[10u8; 32]), ALPN)
            .await
            .unwrap();
        let addr = my_addr(&b);
        let server = tokio::spawn(async move {
            let conn = b.accept().await.unwrap().accept().unwrap().await.unwrap();
            let (mut s, mut r) = conn.accept_bi().await.unwrap();
            let m = recv_msg(&mut r).await.unwrap();
            send_msg(&mut s, &json!({"k": "ECHO", "m": m}))
                .await
                .unwrap();
            let _ = recv_msg(&mut r).await;
            b.close().await;
        });
        let conn = a.connect(addr, ALPN).await.unwrap();
        let (mut s, mut r) = conn.open_bi().await.unwrap();
        let big = "x".repeat(100_000);
        send_msg(&mut s, &json!({"k": "HELLO", "big": big}))
            .await
            .unwrap();
        let back = recv_msg(&mut r).await.unwrap();
        assert_eq!(back["m"]["big"].as_str().unwrap().len(), 100_000);
        assert!(route(&conn).starts_with("direct"), "{}", route(&conn));
        conn.close(VarInt::from_u32(0), b"bye");
        let _ = server.await;
        a.close().await;
    }
}
