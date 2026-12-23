// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The iroh side: endpoints, framed messages, invite and join, and the
//! links between members' daemons.
//!
//! A frame is a 4-byte big-endian length and zlib-compressed JSON, on one
//! bidirectional QUIC stream per link, ALPN `clan-sync/1` (`clan-sync-join/1`
//! for joining), as in Python clansync with iroh 2.0.0 (iroh 1.7).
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

use super::daemon::Ev;
use super::{
    decode_ticket, encode_ticket, err, fail, fetch, join_code, join_proof, members, name_ok,
    need_name, preflight, pub_hex, push, session_ok, signed_session, token_hex, unzlib, wall, zlib,
    Home, Res, ALPN, ALPN_JOIN, LOCAL, MAX_FRAME, R_SESSION,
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
        .alpns(vec![alpn.to_vec()])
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

pub async fn cmd_invite(h: &Home, yes: bool) -> Res<()> {
    let st = h.load("session.json");
    let sk = h.key()?;
    let Some(st) = st else {
        return fail("no session here; run clan sync create or join first");
    };
    if h.running().is_some() {
        return fail(
            "stop \"clan sync run\" in this clone first (Ctrl-C); restart it after the invite",
        );
    }
    let ep = bind(&sk, ALPN_JOIN).await?;
    let r = invite(h, &st, &sk, &ep, yes).await;
    ep.close().await;
    r
}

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

async fn invite(h: &Home, st: &Value, sk: &SecretKey, ep: &Endpoint, yes: bool) -> Res<()> {
    let s0 = &st["s"];
    let secret = token_hex(16);
    let ends = wall() + 3600.0;
    let ep_ticket = EndpointTicket::new(my_addr(ep)).to_string();
    let ticket = encode_ticket(&ep_ticket, &secret, s0["id"].as_str().unwrap_or(""));
    println!("Send this ticket to ONE person, privately. It works once, for the next hour, while this stays open:\n");
    println!("  {ticket}\n\nWaiting for them to join ...");
    while wall() < ends {
        let left = Duration::from_secs_f64((ends - wall()).max(0.0));
        let Ok(Some(inc)) = timeout(left, ep.accept()).await else {
            break;
        };
        match one_join(h, st, sk, &secret, inc, yes).await {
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
    st: &Value,
    sk: &SecretKey,
    secret: &str,
    inc: iroh::endpoint::Incoming,
    yes: bool,
) -> Result<bool, Step> {
    let git = &h.git;
    let accepting = inc.accept().map_err(retry)?;
    let conn: Connection = within(20, accepting).await?;
    let (mut send, mut recv) = within(20, conn.accept_bi()).await?;
    let m = within(20, recv_msg(&mut recv)).await?;
    let key = key_hex(&conn.remote_id());
    let proof = match m.get("proof") {
        Some(Value::String(p)) => p.clone(),
        Some(x) => x.to_string(),
        None => "None".into(),
    };
    if !constant_eq(proof.as_bytes(), join_proof(secret, &key).as_bytes()) {
        println!("  refused a connection with a wrong ticket");
        conn.close(VarInt::from_u32(1), b"bad ticket");
        return Ok(false);
    }
    let name = match m.get("name") {
        Some(Value::String(n)) => n.clone(),
        _ => "None".into(),
    };
    let s0 = &st["s"];
    fetch(git, s0["branch"].as_str().unwrap_or("")).map_err(fatal)?;
    let cur = git
        .read_note(&format!("{LOCAL}r/session"))
        .unwrap_or(Value::Null);
    let known: Vec<String> = members(s0).into_iter().map(|x| x.1).collect();
    if !session_ok(&cur, &known) {
        return Err(fatal(err(
            "the session in git is not signed by a known member",
        )));
    }
    let cur_members = members(&cur);
    if !name_ok(&name) || cur_members.iter().any(|(n, k)| *n == name || *k == key) {
        conn.close(VarInt::from_u32(1), b"name or key already taken");
        println!("  refused {name:?}: name or key already taken");
        return Ok(false);
    }
    let nonce = token_hex(16);
    send_msg(&mut send, &json!({ "nonce": nonce }))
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
    let mut next = cur.clone();
    next["n"] = json!(cur["n"].as_i64().unwrap_or(0) + 1);
    next["members"][&name] = json!(key);
    let mut order = cur["order"].as_array().cloned().unwrap_or_default();
    order.push(json!(name));
    next["order"] = Value::Array(order);
    let s = signed_session(sk, &next);
    let old = git.rev(&format!("{LOCAL}r/session"));
    let parents: Vec<&str> = old.iter().map(String::as_str).collect();
    let c = git.note(&s, &parents).map_err(fatal)?;
    push(
        git,
        &[format!("{c}:{R_SESSION}")],
        &[(R_SESSION, old.as_deref())],
    )
    .map_err(fatal)?;
    let mut st2 = st.clone();
    st2["rev"] = json!(c);
    st2["s"] = s.clone();
    h.save("session.json", &st2).map_err(fatal)?;
    send_msg(&mut send, &json!({"rev": c, "s": s}))
        .await
        .map_err(retry)?;
    let _ = timeout(Duration::from_secs(15), recv_msg(&mut recv)).await;
    println!("'{name}' is in. Now both of you: clan sync run");
    Ok(true)
}

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

pub async fn cmd_join(h: &Home, ticket: &str, name: &str) -> Res<()> {
    let git = &h.git;
    let name = need_name(name)?;
    let branch = preflight(git)?;
    if h.load("session.json").is_some() {
        return fail("this clone is already in a session (clan sync leave)");
    }
    let (ep_t, k, id) = decode_ticket(ticket)?;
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
            &json!({"name": name, "proof": join_proof(k, &me)}),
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
        println!(
            "\nRead this code to the person who invited you:  {}\nWaiting for approval ...",
            join_code(&inviter, &me, nonce)
        );
        let m = timeout(Duration::from_secs(600), recv_msg(&mut recv))
            .await
            .map_err(|_| err("TimeoutError"))??;
        Ok::<_, anyhow::Error>((conn, send, inviter, m))
    };
    let (_conn, mut send, inviter, m) = talk.await.map_err(|e| {
        err(format!(
            "could not join ({e}). Is \"clan sync invite\" still open on the other side? Was the name taken?"
        ))
    })?;
    let s = m.get("s").cloned().unwrap_or(Value::Null);
    if !session_ok(&s, std::slice::from_ref(&inviter))
        || s["id"].as_str() != Some(id)
        || s["members"].get(name).and_then(Value::as_str) != Some(me.as_str())
    {
        return fail("the reply was not a valid membership");
    }
    if s["branch"].as_str() != Some(branch) {
        return fail(format!(
            "check out branch '{}' first, then ask for a new invite",
            s["branch"].as_str().unwrap_or("")
        ));
    }
    h.save(
        "session.json",
        &json!({"me": name, "rev": m.get("rev").cloned().unwrap_or(Value::Null), "s": s}),
    )?;
    let _ = send_msg(&mut send, &json!({"ok": true})).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let order: Vec<String> = s["order"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(String::from))
                .collect()
        })
        .unwrap_or_default();
    println!(
        "You are in, with: {}.\nNext: clan sync run",
        order.join(", ")
    );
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
                None => back = (back * 2.0).min(30.0),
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
