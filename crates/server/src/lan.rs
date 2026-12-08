//! Wifi tables: the host's second way in. Besides the tunnel, the host can listen on the DM's
//! home network, so phones and a TV in the room play straight to this computer, fast, and go on
//! playing when the internet drops. Off until the DM turns it on.
//!
//! Every request comes through one of two doors, and carries which as a `Door`: the tunnel
//! (127.0.0.1, where Cloudflare's connection arrives) or the wifi. Keys made for the wifi start
//! with "w." and only open the wifi door; the website's seat tokens and the DM's real key only
//! open the tunnel's.

pub mod setup;

use crate::error::AppError;
use crate::state::AppState;
use axum::Json;
use axum::extract::{Request, State};
use axum::http::{Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

/// The wifi's own port, beside the tunnel's 4610.
pub const PORT: u16 = 4611;

/// Keys and tokens made for the wifi start with this, so each door can tell them apart.
pub const PREFIX: &str = "w.";

// An old address keeps working this long after the laptop moved to a new one, so the pages
// that were on it can still ask to move.
const OLD_ADDRESS_FOR: Duration = Duration::from_secs(60);

// How often the host looks at its address again.
const LOOK_EVERY: Duration = Duration::from_secs(3);

/// Which way a request came in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Door {
    Tunnel,
    Wifi,
}

// A phone's wifi token ends after a month without use.
const TOKEN_LASTS_MS: i64 = 30 * 24 * 60 * 60 * 1000;
// Its last use is written down at most this often, not on every request.
const NOTE_USE_EVERY_MS: i64 = 60 * 60 * 1000;

/// The seat a token holds, and its table: a website seat token, or a phone's wifi token while
/// it still works. The doors decide which kind may come in which way.
pub fn seat_of(db: &Connection, token: &str) -> rusqlite::Result<Option<(String, String)>> {
    let hash = crate::ids::hash(token);
    if !is_wifi_secret(token) {
        return db
            .query_row(
                "SELECT id, table_id FROM seats WHERE token_hash = ?1",
                [&hash],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional();
    }
    let found: Option<(String, String, i64)> = db
        .query_row(
            "SELECT seat_id, table_id, used_at FROM lan_tokens WHERE token_hash = ?1",
            [&hash],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let now = crate::ids::now();
    match found {
        Some((seat, table, used)) if now - used < TOKEN_LASTS_MS => {
            if now - used > NOTE_USE_EVERY_MS {
                db.execute(
                    "UPDATE lan_tokens SET used_at = ?2 WHERE token_hash = ?1",
                    params![hash, now],
                )?;
            }
            Ok(Some((seat, table)))
        }
        Some(_) => {
            db.execute("DELETE FROM lan_tokens WHERE token_hash = ?1", [&hash])?;
            Ok(None)
        }
        None => Ok(None),
    }
}

/// A new wifi token for a seat, for one phone. Answers the token; only its hash is kept.
pub fn give_token(db: &Connection, table_id: &str, seat_id: &str) -> rusqlite::Result<String> {
    let token = secret();
    let now = crate::ids::now();
    db.execute(
        "INSERT INTO lan_tokens (token_hash, seat_id, table_id, created_at, used_at) VALUES (?1, ?2, ?3, ?4, ?4)",
        params![crate::ids::hash(&token), seat_id, table_id, now],
    )?;
    Ok(token)
}

/// Ends every phone's wifi token and the DM's wifi keys: for a night that went wrong. Phones
/// get back in by scanning the table's code again.
pub fn sign_everyone_out(state: &AppState) -> rusqlite::Result<usize> {
    state.lan.end_dm_keys();
    state.db().execute("DELETE FROM lan_tokens", [])
}

/// A wifi key or token: 32 random bytes, behind the prefix.
pub fn secret() -> String {
    let bytes: [u8; 32] = rand::random();
    format!("{PREFIX}{}", hex::encode(bytes))
}

pub fn is_wifi_secret(secret: &str) -> bool {
    secret.starts_with(PREFIX)
}

// The keys a request brings: a seat token, and the DM's key.
fn secrets(request: &Request) -> [Option<&str>; 2] {
    let header = |name: &str| request.headers().get(name).and_then(|v| v.to_str().ok());
    [
        header("x-seat-token"),
        header("authorization").and_then(|v| v.strip_prefix("Bearer ")),
    ]
}

fn refused(status: StatusCode, message: &str) -> Response {
    AppError::new(status, message).into_response()
}

// A path's parts after "/api", for matching routes by shape.
fn parts(path: &str) -> Vec<&str> {
    path.trim_start_matches("/api")
        .split('/')
        .filter(|p| !p.is_empty())
        .collect()
}

// What a wifi page may never reach, whoever it is: the host's own business (making and
// deleting tables, the invite, the library folder on this computer's screen), joins and saves
// the website signs, and what only the tunnel does.
fn wifi_refuses(method: &Method, path: &str) -> bool {
    let p = parts(path);
    matches!(
        (method, p.as_slice()),
        (&Method::POST, ["tables"])
            | (&Method::DELETE, ["tables", _])
            | (&Method::POST, ["tables", _, "invite"])
            | (&Method::POST, ["tables", _, "library", "open"])
            | (_, ["join", ..])
            | (&Method::PUT, ["seat"])
            | (_, ["lan", "pass"])
            | (_, ["lan", "where"])
    )
}

// The wifi's own routes: only `pass` and `where` are asked through the tunnel.
fn tunnel_refuses(path: &str) -> bool {
    matches!(parts(path).as_slice(), ["lan", rest @ ..] if !matches!(rest, ["pass"] | ["where"]))
}

/// The tunnel's door: wifi keys don't open it.
pub async fn tunnel_door(mut request: Request, next: Next) -> Response {
    if secrets(&request).into_iter().flatten().any(is_wifi_secret) {
        return refused(
            StatusCode::UNAUTHORIZED,
            "That key only works on the DM's wifi table",
        );
    }
    if tunnel_refuses(request.uri().path()) {
        return refused(StatusCode::NOT_FOUND, "Only on the DM's wifi table");
    }
    request.extensions_mut().insert(Door::Tunnel);
    next.run(request).await
}

/// The wifi's door: only the table's own page, at the wifi's own address, with wifi keys.
pub async fn wifi_door(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let host = request
        .headers()
        .get("host")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    // A page on another site that points its own name at this address (DNS rebinding) sends
    // its own name here, and is turned away.
    if !state.lan.accepts_host(host) {
        tracing::warn!("wifi request for another address refused: {host:?}");
        return refused(
            StatusCode::MISDIRECTED_REQUEST,
            "The table didn't accept this. Reload the page",
        );
    }
    let own = format!("http://{host}");
    let origin = request
        .headers()
        .get("origin")
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    // A page left on the old address after the laptop moved may look for it here and move its
    // seat: those two routes answer it across addresses.
    let moving = origin.as_deref().is_some_and(|o| {
        o != own
            && state.lan.is_old_origin(o)
            && matches!(
                parts(request.uri().path()).as_slice(),
                ["lan", "hello"] | ["lan", "move"]
            )
    });
    if !moving && origin.as_deref().is_some_and(|o| o != own) {
        tracing::warn!("wifi request from another page refused: {origin:?}");
        return refused(
            StatusCode::FORBIDDEN,
            "The table didn't accept this. Reload the page",
        );
    }
    if moving && request.method() == Method::OPTIONS {
        return cross_address(
            StatusCode::NO_CONTENT.into_response(),
            origin.as_deref().unwrap_or(""),
        );
    }
    if secrets(&request)
        .into_iter()
        .flatten()
        .any(|secret| !is_wifi_secret(secret))
    {
        return refused(
            StatusCode::UNAUTHORIZED,
            "That key only works through the website",
        );
    }
    if wifi_refuses(request.method(), request.uri().path()) {
        return refused(
            StatusCode::FORBIDDEN,
            "That's done on the DM's laptop, not on the wifi table",
        );
    }
    state.lan.reached();
    request.extensions_mut().insert(Door::Wifi);
    let response = next.run(request).await;
    match origin.filter(|_| moving) {
        Some(origin) => cross_address(response, &origin),
        None => response,
    }
}

// Lets the page on the old address read the answer (and send its seat's key).
fn cross_address(mut response: Response, origin: &str) -> Response {
    let headers = response.headers_mut();
    if let Ok(origin) = origin.parse() {
        headers.insert("access-control-allow-origin", origin);
    }
    headers.insert(
        "access-control-allow-methods",
        axum::http::HeaderValue::from_static("GET, POST"),
    );
    headers.insert(
        "access-control-allow-headers",
        axum::http::HeaderValue::from_static("content-type, x-seat-token, authorization"),
    );
    headers.insert("vary", axum::http::HeaderValue::from_static("origin"));
    response
}

#[derive(Deserialize)]
pub struct Code {
    code: String,
}

/// `POST /api/lan/dm`: the DM's browser swaps the one-time code from the window ("Open the
/// table") for a wifi key. It runs the game on the wifi, and ends with the wifi.
pub async fn dm_sign_in(
    State(state): State<AppState>,
    Json(body): Json<Code>,
) -> crate::error::Result<Json<Value>> {
    if !state.lan.use_code(&body.code) {
        return Err(AppError::new(
            StatusCode::UNAUTHORIZED,
            "That link ran out: press Open the table again on the DM's laptop",
        ));
    }
    Ok(Json(json!({ "key": state.lan.dm_key() })))
}

/// `DELETE /api/lan/dm`: the DM signs out of the wifi table.
pub async fn dm_sign_out(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
) -> StatusCode {
    if let Some(key) = crate::access::Credentials::from(&headers, None).key {
        state.lan.end_dm_key(&key);
    }
    StatusCode::NO_CONTENT
}

// A pass lasts a minute; a standby one twelve hours. A seat keeps at most a few standby ones.
const PASS_MS: i64 = 60 * 1000;
const STANDBY_MS: i64 = 12 * 60 * 60 * 1000;
const MOST_STANDBY: i64 = 3;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PassAsk {
    party_id: String,
    #[serde(default)]
    standby: bool,
}

fn wifi_url(state: &AppState) -> Option<String> {
    state.lan.address().map(|a| format!("http://{a}"))
}

/// `POST /api/lan/pass`, through the tunnel: a page that holds a seat (or the DM) gets a
/// one-time pass onto the wifi table, and where the wifi table is. The website asks for one to
/// sign a scanning phone in; the map room, to switch to the wifi or to keep in case the internet
/// drops (`standby`).
pub async fn make_pass(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(ask): Json<PassAsk>,
) -> crate::error::Result<Json<Value>> {
    let access = crate::access::at_table(
        &state,
        &ask.party_id,
        &crate::access::Credentials::from(&headers, None),
    )?;
    let Some(address) = wifi_url(&state) else {
        return Err(AppError::conflict("The DM's wifi table is off"));
    };
    // The DM's own (not a co-DM's: they hold a seat).
    let seat = if access.role == crate::access::Role::Dm {
        None
    } else {
        let token = headers
            .get("x-seat-token")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("");
        let db = state.db();
        seat_of(&db, token)?.map(|(seat, _)| seat)
    };
    let pass = crate::ids::secret();
    let now = crate::ids::now();
    let expires = now + if ask.standby { STANDBY_MS } else { PASS_MS };
    {
        let db = state.db();
        db.execute("DELETE FROM lan_passes WHERE expires_at < ?1", [now])?;
        db.execute(
            "INSERT INTO lan_passes (pass_hash, table_id, seat_id, standby, expires_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![crate::ids::hash(&pass), ask.party_id, seat, ask.standby, expires],
        )?;
        // Only the newest few standby passes per seat: a page asks for a new one every hour.
        if ask.standby {
            db.execute(
                "DELETE FROM lan_passes WHERE standby = 1 AND table_id = ?1 AND seat_id IS ?2 AND pass_hash NOT IN (
                    SELECT pass_hash FROM lan_passes WHERE standby = 1 AND table_id = ?1 AND seat_id IS ?2
                    ORDER BY expires_at DESC LIMIT ?3)",
                params![ask.party_id, seat, MOST_STANDBY],
            )?;
        }
    }
    Ok(Json(json!({
        "pass": pass,
        "address": address,
        "expiresAt": crate::ids::iso(expires),
    })))
}

/// `GET /api/lan/hello`, on the wifi: which host this is, and nothing else. A page that lost
/// the table looks along its network for the same install id.
pub async fn hello(State(state): State<AppState>) -> Json<Value> {
    Json(json!({
        "app": "yuki-vtt-server",
        "install": state.lan.install_id(),
        "version": env!("CARGO_PKG_VERSION"),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MoveAsk {
    party_id: String,
}

/// `POST /api/lan/move`, on the wifi (also from a page still on the laptop's old address): a
/// one-time pass for this page's own seat (or the DM's key) at the new address. Using it gives
/// a fresh token there and ends the old one, so a copied link can't take the seat.
pub async fn move_seat(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    Json(ask): Json<MoveAsk>,
) -> crate::error::Result<Json<Value>> {
    let credentials = crate::access::Credentials::from(&headers, None);
    let access = crate::access::at_table(&state, &ask.party_id, &credentials)?;
    let (seat, old) = if access.role == crate::access::Role::Dm {
        (None, credentials.key.clone())
    } else {
        let token = credentials.seat.clone().unwrap_or_default();
        let seat = seat_of(&state.db(), &token)?.map(|(seat, _)| seat);
        (seat, Some(token))
    };
    let pass = crate::ids::secret();
    let expires = crate::ids::now() + PASS_MS;
    state.db().execute(
        "INSERT INTO lan_passes (pass_hash, table_id, seat_id, standby, expires_at, ends_token) VALUES (?1, ?2, ?3, 0, ?4, ?5)",
        params![crate::ids::hash(&pass), ask.party_id, seat, expires, old.map(|t| crate::ids::hash(&t))],
    )?;
    Ok(Json(json!({ "code": pass })))
}

/// `POST /api/lan/pass/use`, on the wifi: the pass becomes this phone's wifi token for the
/// seat (or the DM's wifi key). The page the pass came from hears that the seat moved.
pub async fn use_pass(
    State(state): State<AppState>,
    Json(body): Json<Code>,
) -> crate::error::Result<Json<Value>> {
    let hash = crate::ids::hash(&body.code);
    let found: Option<(String, Option<String>, i64, Option<String>)> = {
        let db = state.db();
        let found = db
            .query_row(
                "SELECT table_id, seat_id, expires_at, ends_token FROM lan_passes WHERE pass_hash = ?1",
                [&hash],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .optional()?;
        db.execute("DELETE FROM lan_passes WHERE pass_hash = ?1", [&hash])?;
        found
    };
    let ran_out = || {
        AppError::new(
            StatusCode::UNAUTHORIZED,
            "That link ran out: scan the table's code again",
        )
    };
    let (table_id, seat_id, expires, ends) = found.ok_or_else(ran_out)?;
    if expires < crate::ids::now() {
        return Err(ran_out());
    }
    // A move ends the token (or DM key) it was made with.
    if let Some(ends) = &ends {
        match &seat_id {
            Some(_) => {
                state
                    .db()
                    .execute("DELETE FROM lan_tokens WHERE token_hash = ?1", [ends])?;
            }
            None => state.lan.end_dm_key_hash(ends),
        }
    }
    let answer = match &seat_id {
        None => json!({ "partyId": table_id, "key": state.lan.dm_key() }),
        Some(seat) => {
            let db = state.db();
            let token = give_token(&db, &table_id, seat)?;
            let screen: String =
                db.query_row("SELECT kind FROM seats WHERE id = ?1", [seat], |row| {
                    row.get(0)
                })?;
            json!({ "partyId": table_id, "seatId": seat, "seatToken": token, "screen": screen == "screen" })
        }
    };
    state.events.moved(&table_id, seat_id.as_deref());
    Ok(Json(answer))
}

#[derive(Deserialize)]
pub struct WhereAsk {
    table: String,
}

/// `GET /api/lan/where?table=`, through the tunnel, for anyone at the table: whether the wifi
/// table is on, where, and whether the one asking looks to be in the room (on the same home
/// connection as this laptop), for the "switch to the faster wifi" offer.
pub async fn where_is(
    State(state): State<AppState>,
    axum::extract::Query(ask): axum::extract::Query<WhereAsk>,
    request: Request,
) -> crate::error::Result<Json<Value>> {
    let credentials = crate::access::Credentials::from(request.headers(), None);
    crate::access::at_table(&state, &ask.table, &credentials)?;
    let Some(address) = wifi_url(&state) else {
        return Ok(Json(json!({ "on": false, "here": false })));
    };
    let asking = crate::limits::client(
        request.headers(),
        request
            .extensions()
            .get::<axum::extract::ConnectInfo<SocketAddr>>()
            .map(|info| info.0.ip()),
    )
    .and_then(|ip| ip.parse::<IpAddr>().ok());
    let here = match (asking, state.lan.public_ip()) {
        (Some(a), Some(b)) => same_home(a, b),
        _ => false,
    };
    Ok(Json(
        json!({ "on": true, "address": address, "here": here }),
    ))
}

/// Two internet addresses of the same home connection: the same IPv4 address, or the same
/// first half of an IPv6 one (a home's /64).
pub fn same_home(a: IpAddr, b: IpAddr) -> bool {
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => a == b,
        (IpAddr::V6(a), IpAddr::V6(b)) => a.segments()[..4] == b.segments()[..4],
        _ => false,
    }
}

// Claims nobody answered in a day are forgotten; a table has at most this many waiting.
const CLAIM_WAITS_MS: i64 = 24 * 60 * 60 * 1000;
const MOST_CLAIMS: i64 = 10;

#[derive(Deserialize)]
pub struct Invited {
    invite: String,
}

/// `POST /api/lan/seats`, on the wifi: the table the room's code is for, and its seats with a
/// character (names and classes only, no sheets), for a phone with no internet to pick one.
pub async fn seats(
    State(state): State<AppState>,
    Json(body): Json<Invited>,
) -> crate::error::Result<Json<Value>> {
    let db = state.db();
    let (table_id, name) = crate::seats::table_of_invite(&db, &body.invite)?;
    let mut rows = db.prepare(
        "SELECT id, snapshot FROM seats WHERE table_id = ?1 AND kind = 'character' ORDER BY created_at",
    )?;
    let seats = rows
        .query_map([&table_id], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
        .into_iter()
        .map(|(id, text)| {
            let snapshot: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            json!({
                "seatId": id,
                "name": snapshot["summary"]["name"].as_str().unwrap_or("A character"),
                "classes": snapshot["summary"]["classes"].as_str().unwrap_or(""),
            })
        })
        .collect::<Vec<_>>();
    Ok(Json(
        json!({ "partyId": table_id, "name": name, "seats": seats }),
    ))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Claim {
    invite: String,
    seat_id: String,
}

/// `POST /api/lan/claim`, on the wifi: a phone asks the DM for a seat already at the table.
/// It waits with the token it's given, as a newcomer does; on the DM's yes the token is its
/// wifi token for the seat.
pub async fn claim(
    State(state): State<AppState>,
    Json(body): Json<Claim>,
) -> crate::error::Result<(StatusCode, Json<Value>)> {
    let token = secret();
    let table_id = {
        let db = state.db();
        let (table_id, _) = crate::seats::table_of_invite(&db, &body.invite)?;
        let now = crate::ids::now();
        db.execute(
            "DELETE FROM lan_claims WHERE created_at < ?1",
            [now - CLAIM_WAITS_MS],
        )?;
        let known: Option<String> = db
            .query_row(
                "SELECT id FROM seats WHERE id = ?1 AND table_id = ?2 AND kind = 'character'",
                [&body.seat_id, &table_id],
                |row| row.get(0),
            )
            .optional()?;
        if known.is_none() {
            return Err(AppError::not_found(
                "That seat isn't at this table any more",
            ));
        }
        let waiting: i64 = db.query_row(
            "SELECT COUNT(*) FROM lan_claims WHERE table_id = ?1",
            [&table_id],
            |row| row.get(0),
        )?;
        if waiting >= MOST_CLAIMS {
            return Err(AppError::forbidden(
                "Too many people are waiting: ask the DM to answer them first",
            ));
        }
        db.execute(
            "INSERT INTO lan_claims (id, table_id, seat_id, token_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![crate::ids::id(), table_id, body.seat_id, crate::ids::hash(&token), now],
        )?;
        table_id
    };
    state.events.changed(&table_id);
    Ok((
        StatusCode::CREATED,
        Json(
            json!({ "partyId": table_id, "seatId": body.seat_id, "seatToken": token, "waiting": true }),
        ),
    ))
}

/// The phones waiting at a table for a seat, as the DM sees them.
pub fn claims(db: &Connection, table_id: &str) -> crate::error::Result<Vec<Value>> {
    let mut rows = db.prepare(
        "SELECT c.id, s.snapshot, c.created_at, s.kind FROM lan_claims c JOIN seats s ON s.id = c.seat_id WHERE c.table_id = ?1 AND c.created_at >= ?2 ORDER BY c.created_at",
    )?;
    let found = rows
        .query_map(
            params![table_id, crate::ids::now() - CLAIM_WAITS_MS],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(found
        .into_iter()
        .map(|(id, text, at, kind)| {
            let snapshot: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
            let screen = kind == "screen";
            let (name, classes) = if screen {
                ("A TV screen", "Shows the map")
            } else {
                (
                    snapshot["summary"]["name"]
                        .as_str()
                        .unwrap_or("A character"),
                    snapshot["summary"]["classes"].as_str().unwrap_or(""),
                )
            };
            json!({
                "id": id,
                "name": name,
                "classes": classes,
                "account": true,
                "wifi": true,
                "screen": screen,
                "at": crate::ids::iso(at),
            })
        })
        .collect())
}

/// Whether a token is a phone's claim still waiting for the DM.
pub fn claim_waiting(db: &Connection, token: &str) -> rusqlite::Result<bool> {
    let count: i64 = db.query_row(
        "SELECT COUNT(*) FROM lan_claims WHERE token_hash = ?1 AND created_at >= ?2",
        params![crate::ids::hash(token), crate::ids::now() - CLAIM_WAITS_MS],
        |row| row.get(0),
    )?;
    Ok(count > 0)
}

/// The DM's answer to a phone's claim. False when no claim had that id.
pub fn answer_claim(
    state: &AppState,
    table_id: &str,
    claim_id: &str,
    accept: bool,
) -> crate::error::Result<bool> {
    {
        let db = state.db();
        let found: Option<(String, String)> = db
            .query_row(
                "SELECT seat_id, token_hash FROM lan_claims WHERE table_id = ?1 AND id = ?2",
                [table_id, claim_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((seat_id, token_hash)) = found else {
            return Ok(false);
        };
        if accept {
            db.execute(
                "INSERT INTO lan_tokens (token_hash, seat_id, table_id, created_at, used_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![token_hash, seat_id, table_id, crate::ids::now()],
            )?;
        }
        db.execute("DELETE FROM lan_claims WHERE id = ?1", [claim_id])?;
        // A screen turned away was only sat down to wait: it goes.
        if !accept {
            db.execute(
                "DELETE FROM seats WHERE id = ?1 AND kind = 'screen'",
                [&seat_id],
            )?;
        }
    }
    state.events.changed(table_id);
    Ok(true)
}

/// `GET /api/lan/shown`, on the wifi: the table the DM's window shows the room, for a TV that
/// typed the short address (it has no code to sit down with, so it asks the DM).
pub async fn shown(State(state): State<AppState>) -> crate::error::Result<Json<Value>> {
    let Some(table_id) = state.lan.shown() else {
        return Ok(Json(Value::Null));
    };
    let name: Option<String> = state
        .db()
        .query_row(
            "SELECT name FROM tables WHERE id = ?1",
            [&table_id],
            |row| row.get(0),
        )
        .optional()?;
    Ok(Json(match name {
        Some(name) => json!({ "partyId": table_id, "name": name }),
        None => Value::Null,
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScreenAsk {
    invite: Option<String>,
    party_id: Option<String>,
}

/// `POST /api/lan/screen`, on the wifi: a TV sits down as a screen with the room's code, as
/// the website's screen link does, and gets a wifi token.
pub async fn screen(
    State(state): State<AppState>,
    Json(body): Json<ScreenAsk>,
) -> crate::error::Result<(StatusCode, Json<Value>)> {
    // With the room's code it sits down at once; with only the shown table, it asks the DM.
    let invite = match (&body.invite, &body.party_id) {
        (Some(invite), _) => invite.clone(),
        (None, Some(party)) if state.lan.shown().as_ref() == Some(party) => {
            let invite: String = state.db().query_row(
                "SELECT invite_token FROM tables WHERE id = ?1",
                [party],
                |row| row.get(0),
            )?;
            return ask_for_screen(&state, &invite);
        }
        _ => return Err(AppError::not_found("Scan the TV code on the DM's laptop")),
    };
    let (table_id, seat_id, token) = {
        let db = state.db();
        // The seat's own website token is never handed out: the TV only holds a wifi one.
        let (table_id, seat_id, _) = crate::seats::sit_screen(&db, &invite)?;
        let token = give_token(&db, &table_id, &seat_id)?;
        (table_id, seat_id, token)
    };
    state.events.changed(&table_id);
    Ok((
        StatusCode::CREATED,
        Json(json!({ "partyId": table_id, "seatId": seat_id, "seatToken": token, "screen": true })),
    ))
}

// A TV with only the address: its screen seat waits as a claim until the DM says yes (and goes
// again if they say no).
fn ask_for_screen(
    state: &AppState,
    invite: &str,
) -> crate::error::Result<(StatusCode, Json<Value>)> {
    let token = secret();
    let (table_id, seat_id) = {
        let db = state.db();
        let waiting: i64 = db.query_row(
            "SELECT COUNT(*) FROM lan_claims c JOIN seats s ON s.id = c.seat_id WHERE s.kind = 'screen'",
            [],
            |row| row.get(0),
        )?;
        if waiting >= MOST_CLAIMS {
            return Err(AppError::forbidden(
                "Too many screens are waiting: ask the DM to answer them first",
            ));
        }
        let (table_id, seat_id, _) = crate::seats::sit_screen(&db, invite)?;
        db.execute(
            "INSERT INTO lan_claims (id, table_id, seat_id, token_hash, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
            params![crate::ids::id(), table_id, seat_id, crate::ids::hash(&token), crate::ids::now()],
        )?;
        (table_id, seat_id)
    };
    state.events.changed(&table_id);
    Ok((
        StatusCode::CREATED,
        Json(
            json!({ "partyId": table_id, "seatId": seat_id, "seatToken": token, "screen": true, "waiting": true }),
        ),
    ))
}

/// What the host keeps about the wifi while it runs.
#[derive(Clone, Default)]
pub struct Lan {
    inner: Arc<Inner>,
}

#[derive(Default)]
struct Inner {
    // Where the wifi listens now; none while it's off.
    address: Mutex<Option<SocketAddr>>,
    // The address it moved away from, and until when that one still works.
    old: Mutex<Option<(SocketAddr, Instant)>>,
    // The hashes of the DM's wifi keys. Only in memory: turning the wifi off, or quitting,
    // ends them all.
    dm_keys: Mutex<HashSet<String>>,
    // One-time codes for the DM's sign-in and moves, by hash, with when they stop working.
    codes: Mutex<HashMap<String, Instant>>,
    // This host's address on the internet, as the website last saw it.
    public_ip: Mutex<Option<IpAddr>>,
    // A random id made once per data folder, so a page looking for the host after it moved
    // finds this one and not another host on the same wifi.
    install_id: Mutex<String>,
    // A web app folder to serve instead of the downloaded pack (for trying out a local build).
    pack_dir: Mutex<Option<std::path::PathBuf>>,
    // The paired website, for the wifi page to sign players in at while there's internet.
    website: Mutex<Option<String>>,
    // Who has a table open right now, by connection, with the door they came through.
    connected: Mutex<HashMap<u64, Connected>>,
    next_connection: std::sync::atomic::AtomicU64,
    // When the wifi opened, and whether any device has reached it since.
    opened_at: Mutex<Option<Instant>>,
    reached: std::sync::atomic::AtomicBool,
    // The table the window shows the room, which a TV that typed the short address asks for.
    shown: Mutex<Option<String>>,
}

/// Someone with a table open, as the window lists them.
#[derive(Debug, Clone, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Connected {
    pub table_id: String,
    pub name: String,
    pub wifi: bool,
}

/// Held while a live channel is open; the window stops listing it once dropped.
pub struct Here {
    lan: Lan,
    id: u64,
}

impl Drop for Here {
    fn drop(&mut self) {
        locked(&self.lan.inner.connected).remove(&self.id);
    }
}

fn locked<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|p| p.into_inner())
}

impl Lan {
    /// Where the wifi listens now.
    pub fn address(&self) -> Option<SocketAddr> {
        *locked(&self.inner.address)
    }

    /// The addresses a wifi request may name in its `Host`: the current one, and the old one
    /// for a minute after a move.
    pub fn accepts_host(&self, host: &str) -> bool {
        let current = self.address().is_some_and(|a| a.to_string() == host);
        let old = locked(&self.inner.old)
            .is_some_and(|(a, until)| until > Instant::now() && a.to_string() == host);
        current || old
    }

    /// A page still on the address the laptop moved away from (for a minute): it may look for
    /// the host at its new address, and move its seat there.
    pub fn is_old_origin(&self, origin: &str) -> bool {
        locked(&self.inner.old)
            .is_some_and(|(a, until)| until > Instant::now() && origin == format!("http://{a}"))
    }

    /// Ends a DM wifi key known only by its hash (a move made with it was used).
    pub fn end_dm_key_hash(&self, hash: &str) {
        locked(&self.inner.dm_keys).remove(hash);
    }

    /// Where the wifi listens now: set by the listener as it opens and moves (and by tests).
    pub fn set_address(&self, address: Option<SocketAddr>) {
        if address.is_some() {
            locked(&self.inner.opened_at).get_or_insert_with(Instant::now);
        }
        let mut current = locked(&self.inner.address);
        if let Some(before) = *current
            && Some(before) != address
        {
            *locked(&self.inner.old) = Some((before, Instant::now() + OLD_ADDRESS_FOR));
        }
        *current = address;
    }

    /// Notes a live channel being open, until the answer is dropped.
    pub fn connected(&self, door: Door, table_id: &str, name: &str) -> Here {
        let id = self
            .inner
            .next_connection
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        locked(&self.inner.connected).insert(
            id,
            Connected {
                table_id: table_id.to_string(),
                name: name.to_string(),
                wifi: door == Door::Wifi,
            },
        );
        Here {
            lan: self.clone(),
            id,
        }
    }

    /// Everyone with a table open now.
    pub fn everyone(&self) -> Vec<Connected> {
        let mut all: Vec<Connected> = locked(&self.inner.connected).values().cloned().collect();
        all.sort_by(|a, b| a.name.cmp(&b.name));
        all
    }

    /// A device reached the wifi table.
    pub fn reached(&self) {
        self.inner
            .reached
            .store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// The wifi has been on a couple of minutes and no device has reached it: the window's
    /// "nobody connected" hint.
    pub fn nobody_yet(&self) -> bool {
        let opened = *locked(&self.inner.opened_at);
        opened.is_some_and(|at| at.elapsed() > Duration::from_secs(120))
            && !self
                .inner
                .reached
                .load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn shown(&self) -> Option<String> {
        locked(&self.inner.shown).clone()
    }

    pub fn show(&self, table_id: Option<String>) {
        *locked(&self.inner.shown) = table_id;
    }

    /// Turning the wifi off forgets where it was and ends the DM's wifi keys.
    pub fn forget(&self) {
        *locked(&self.inner.opened_at) = None;
        self.inner
            .reached
            .store(false, std::sync::atomic::Ordering::Relaxed);
        *locked(&self.inner.address) = None;
        *locked(&self.inner.old) = None;
        locked(&self.inner.dm_keys).clear();
        locked(&self.inner.codes).clear();
    }

    pub fn install_id(&self) -> String {
        locked(&self.inner.install_id).clone()
    }

    pub fn set_install_id(&self, id: String) {
        *locked(&self.inner.install_id) = id;
    }

    /// Where the wifi table's pages come from: the downloaded pack, or a folder given instead.
    pub fn pack_dir(&self, data: &std::path::Path) -> std::path::PathBuf {
        locked(&self.inner.pack_dir)
            .clone()
            .unwrap_or_else(|| crate::pack::folder(data))
    }

    pub fn website(&self) -> Option<String> {
        locked(&self.inner.website).clone()
    }

    pub fn set_website(&self, website: Option<String>) {
        *locked(&self.inner.website) = website;
    }

    pub fn set_pack_dir(&self, dir: Option<std::path::PathBuf>) {
        *locked(&self.inner.pack_dir) = dir;
    }

    pub fn public_ip(&self) -> Option<IpAddr> {
        *locked(&self.inner.public_ip)
    }

    pub fn set_public_ip(&self, ip: Option<IpAddr>) {
        *locked(&self.inner.public_ip) = ip;
    }

    /// A one-time code, good for a minute, for the DM's sign-in or a move.
    pub fn code(&self) -> String {
        let code = crate::ids::secret();
        let mut codes = locked(&self.inner.codes);
        let now = Instant::now();
        codes.retain(|_, until| *until > now);
        codes.insert(crate::ids::hash(&code), now + Duration::from_secs(60));
        code
    }

    /// Uses up a code; false when it's unknown or ran out.
    pub fn use_code(&self, code: &str) -> bool {
        locked(&self.inner.codes)
            .remove(&crate::ids::hash(code))
            .is_some_and(|until| until > Instant::now())
    }

    /// A new wifi key for the DM.
    pub fn dm_key(&self) -> String {
        let key = secret();
        locked(&self.inner.dm_keys).insert(crate::ids::hash(&key));
        key
    }

    pub fn is_dm_key(&self, key: &str) -> bool {
        locked(&self.inner.dm_keys).contains(&crate::ids::hash(key))
    }

    pub fn end_dm_key(&self, key: &str) {
        locked(&self.inner.dm_keys).remove(&crate::ids::hash(key));
    }

    pub fn end_dm_keys(&self) {
        locked(&self.inner.dm_keys).clear();
    }
}

/// A network the laptop is on, as the window offers it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Network {
    /// The adapter's own name (`wlan0`, or a GUID on Windows).
    pub adapter: String,
    /// What people see: "Wifi" or "Cable", with the adapter's friendly name where there is one.
    pub label: String,
    pub wireless: bool,
    pub address: Ipv4Addr,
    /// The address range, like "192.168.1.0/24": with the adapter, how the host remembers a
    /// network.
    pub range: String,
}

/// An adapter as the system lists it, before choosing.
#[derive(Debug, Clone)]
pub struct Adapter {
    pub name: String,
    pub friendly: Option<String>,
    pub wireless: bool,
    pub wired: bool,
    pub up: bool,
    pub addresses: Vec<(Ipv4Addr, u8)>,
}

// Names of VPNs and virtual networks, which phones in the room can't reach.
const VIRTUAL: [&str; 14] = [
    "tun",
    "tap",
    "wg",
    "utun",
    "tailscale",
    "zt",
    "docker",
    "br-",
    "virbr",
    "veth",
    "vmnet",
    "vboxnet",
    "vethernet",
    "lo",
];

fn is_virtual(name: &str) -> bool {
    let name = name.to_lowercase();
    VIRTUAL.iter().any(|v| name.starts_with(v))
}

/// Home-network addresses: 10.x, 172.16 to 172.31, 192.168.
pub fn is_private(ip: Ipv4Addr) -> bool {
    ip.is_private()
}

/// The networks phones could reach this laptop on: private addresses on wifi or wired
/// adapters that are up, never VPNs or virtual ones. Wifi first.
pub fn usable(adapters: Vec<Adapter>) -> Vec<Network> {
    let mut found: Vec<Network> = adapters
        .into_iter()
        .filter(|a| a.up && (a.wireless || a.wired))
        .filter(|a| !is_virtual(&a.name) && !a.friendly.as_deref().is_some_and(is_virtual))
        .flat_map(|a| {
            let kind = if a.wireless { "Wifi" } else { "Cable" };
            let label = match &a.friendly {
                Some(friendly) if friendly != kind => format!("{kind} ({friendly})"),
                _ => kind.to_string(),
            };
            a.addresses
                .into_iter()
                .filter(|(ip, _)| is_private(*ip))
                .map(move |(ip, prefix)| Network {
                    adapter: a.name.clone(),
                    label: label.clone(),
                    wireless: a.wireless,
                    address: ip,
                    range: range(ip, prefix),
                })
        })
        .collect();
    found.sort_by_key(|n| !n.wireless);
    found
}

fn range(ip: Ipv4Addr, prefix: u8) -> String {
    let prefix = prefix.min(32);
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    format!("{}/{prefix}", Ipv4Addr::from(u32::from(ip) & mask))
}

/// The adapters on this computer right now.
pub fn adapters() -> Vec<Adapter> {
    netdev::get_interfaces()
        .into_iter()
        .map(|i| Adapter {
            wireless: i.if_type == netdev::interface::InterfaceType::Wireless80211,
            wired: matches!(
                i.if_type,
                netdev::interface::InterfaceType::Ethernet
                    | netdev::interface::InterfaceType::FastEthernetT
                    | netdev::interface::InterfaceType::FastEthernetFx
                    | netdev::interface::InterfaceType::GigabitEthernet
            ),
            up: i.is_up() && !i.is_loopback(),
            addresses: i.ipv4.iter().map(|n| (n.addr(), n.prefix_len())).collect(),
            friendly: i.friendly_name.clone(),
            name: i.name,
        })
        .collect()
}

/// The networks phones could reach this laptop on, now.
pub fn networks() -> Vec<Network> {
    usable(adapters())
}

/// The address an adapter has now, when it's still one phones could reach.
fn address_of(adapter: &str) -> Option<Ipv4Addr> {
    networks()
        .into_iter()
        .find(|n| n.adapter == adapter)
        .map(|n| n.address)
}

/// The wifi listener while it's on. It follows the adapter's address: when the address
/// changes, it opens on the new one first and then closes the old.
pub struct Listener {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
    lan: Lan,
}

impl Listener {
    /// Opens the wifi door on an adapter. Fails at once when the address can't be listened on
    /// (taken, or gone already), so the window can say so.
    pub async fn open(state: AppState, adapter: String, port: u16) -> Result<Self, String> {
        let ip = address_of(&adapter).ok_or("That network isn't there any more")?;
        let first = serve(state.clone(), SocketAddr::from((ip, port))).await?;
        state.lan.set_address(Some(first.address));
        let (stop, mut stopped) = watch::channel(false);
        let lan = state.lan.clone();
        let task = tokio::spawn(async move {
            let mut current = Some(first);
            loop {
                tokio::select! {
                    _ = tokio::time::sleep(LOOK_EVERY) => {}
                    _ = stopped.changed() => break,
                }
                let now = address_of(&adapter);
                if now.map(IpAddr::V4) == current.as_ref().map(|s| s.address.ip()) {
                    continue;
                }
                let Some(ip) = now else {
                    // The laptop left the network: the old address is dead.
                    if let Some(old) = current.take() {
                        tracing::info!("the wifi address {} went away", old.address);
                        old.close();
                    }
                    state.lan.set_address(None);
                    continue;
                };
                match serve(state.clone(), SocketAddr::from((ip, port))).await {
                    Ok(new) => {
                        tracing::info!("the wifi moved to {}", new.address);
                        state.lan.set_address(Some(new.address));
                        if let Some(old) = current.replace(new) {
                            old.close();
                        }
                    }
                    // Not ready yet: tried again on the next look.
                    Err(error) => tracing::warn!("{error}"),
                }
            }
            if let Some(last) = current {
                last.close();
            }
        });
        Ok(Self { stop, task, lan })
    }

    /// Closes the wifi door and ends every wifi key the DM holds.
    pub async fn close(self) {
        let _ = self.stop.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(3), self.task).await;
        self.lan.forget();
    }
}

// One open listener on one address.
struct Served {
    address: SocketAddr,
    stop: tokio::sync::oneshot::Sender<()>,
}

impl Served {
    fn close(self) {
        let _ = self.stop.send(());
    }
}

async fn serve(state: AppState, address: SocketAddr) -> Result<Served, String> {
    let listener = tokio::net::TcpListener::bind(address)
        .await
        .map_err(|error| format!("Couldn't open the wifi table on {address}: {error}"))?;
    let (stop, stopped) = tokio::sync::oneshot::channel();
    let router = crate::wifi_app(state);
    tokio::spawn(async move {
        let served = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async {
            let _ = stopped.await;
        })
        .await;
        if let Err(error) = served {
            tracing::warn!("the wifi table on {address} stopped: {error}");
        }
    });
    tracing::info!("wifi table on http://{address}");
    Ok(Served { address, stop })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(name: &str, wireless: bool, ip: [u8; 4], prefix: u8) -> Adapter {
        Adapter {
            name: name.into(),
            friendly: None,
            wireless,
            wired: !wireless,
            up: true,
            addresses: vec![(Ipv4Addr::from(ip), prefix)],
        }
    }

    #[test]
    fn offers_home_networks_wifi_first_and_never_vpns() {
        let found = usable(vec![
            adapter("enp3s0", false, [192, 168, 1, 20], 24),
            adapter("wlan0", true, [192, 168, 1, 150], 24),
            adapter("tailscale0", false, [100, 64, 0, 3], 10),
            adapter("wg0", false, [10, 8, 0, 2], 24),
            adapter("docker0", false, [172, 17, 0, 1], 16),
            adapter("br-5b4d1c266c66", false, [172, 18, 0, 1], 16),
            adapter("eth1", false, [8, 8, 4, 4], 24),
        ]);
        let names: Vec<&str> = found.iter().map(|n| n.adapter.as_str()).collect();
        assert_eq!(names, ["wlan0", "enp3s0"]);
        assert_eq!(found[0].label, "Wifi");
        assert_eq!(found[0].range, "192.168.1.0/24");
        assert_eq!(found[1].label, "Cable");
    }

    #[test]
    fn leaves_out_adapters_that_are_down_or_neither_wifi_nor_cable() {
        let mut down = adapter("wlan0", true, [192, 168, 1, 150], 24);
        down.up = false;
        let mut other = adapter("ppp0", false, [10, 0, 0, 2], 32);
        other.wired = false;
        assert!(usable(vec![down, other]).is_empty());
    }

    #[test]
    fn names_windows_adapters_by_their_friendly_name() {
        let mut wifi = adapter(
            "{6B29FC40-CA47-1067-B31D-00DD010662DA}",
            true,
            [10, 0, 0, 5],
            8,
        );
        wifi.friendly = Some("Wi-Fi 2".into());
        let mut hyperv = adapter("{0000}", false, [172, 20, 0, 1], 20);
        hyperv.friendly = Some("vEthernet (WSL)".into());
        let found = usable(vec![wifi, hyperv]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].label, "Wifi (Wi-Fi 2)");
        assert_eq!(found[0].range, "10.0.0.0/8");
    }

    #[test]
    fn keeps_the_old_address_working_for_a_minute_after_a_move() {
        let lan = Lan::default();
        lan.set_address(Some("192.168.1.23:4611".parse().unwrap()));
        assert!(lan.accepts_host("192.168.1.23:4611"));
        lan.set_address(Some("192.168.1.40:4611".parse().unwrap()));
        assert!(lan.accepts_host("192.168.1.40:4611"));
        assert!(lan.accepts_host("192.168.1.23:4611"));
        assert!(!lan.accepts_host("192.168.1.99:4611"));
        lan.forget();
        assert!(!lan.accepts_host("192.168.1.40:4611"));
        assert!(!lan.accepts_host("192.168.1.23:4611"));
    }

    #[test]
    fn tells_one_home_connection_from_another() {
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        assert!(same_home(ip("203.0.113.7"), ip("203.0.113.7")));
        assert!(!same_home(ip("203.0.113.7"), ip("203.0.113.8")));
        assert!(same_home(
            ip("2001:db8:1:2::10"),
            ip("2001:db8:1:2:abcd::99")
        ));
        assert!(!same_home(ip("2001:db8:1:2::10"), ip("2001:db8:1:3::10")));
        assert!(!same_home(ip("203.0.113.7"), ip("2001:db8::1")));
    }

    #[test]
    fn codes_work_once_and_dm_keys_end_with_the_wifi() {
        let lan = Lan::default();
        let code = lan.code();
        assert!(lan.use_code(&code));
        assert!(!lan.use_code(&code));
        assert!(!lan.use_code("made-up"));
        let key = lan.dm_key();
        assert!(is_wifi_secret(&key));
        assert!(lan.is_dm_key(&key));
        lan.forget();
        assert!(!lan.is_dm_key(&key));
    }
}
