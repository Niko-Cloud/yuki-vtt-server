//! A character the DM plays: in the fight as one of the DM's, and players are told nothing of it
//! but what they'd get of a monster, until the DM shows it.

mod common;

use axum::Router;
use axum::http::StatusCode;
use common::*;
use serde_json::{Value, json};
use yuki_vtt_server::state::{AppState, Config};
use yuki_vtt_server::{app, backup, db, ids};

// The website's signed copy of a character saved to the DM's account.
fn own(table: &str, name: &str, character: &str) -> Value {
    let plain = signed(name, "dm-1", 16, fresh(), For::Join(table));
    let mut snapshot: Value = serde_json::from_str(plain["snapshot"].as_str().unwrap()).unwrap();
    snapshot["characterId"] = json!(character);
    sign(&snapshot.to_string())
}

async fn ok(app: &Router, who: As<'_>, method: &str, path: &str, body: Option<Value>) -> Value {
    let (status, answer) = call(app, who, method, path, body).await;
    assert!(status.is_success(), "{method} {path}: {status} {answer}");
    answer
}

async fn view(app: &Router, who: As<'_>, t: &Table) -> Value {
    ok(app, who, "GET", &format!("/tables/{}", t.id), None).await
}

fn fighter(view: &Value, name: &str) -> Value {
    let fighters = view["encounter"]["combatants"].as_array().unwrap();
    let found = fighters.iter().find(|c| c["name"] == name);
    found.cloned().unwrap_or(Value::Null)
}

// A table with a player seated, a fight going on, and the DM's Vexaline in it: the player's seat
// token, and what the host answered about her.
async fn fighting(app: &Router) -> (Table, String, Value) {
    let t = table(app).await;
    let (_, token) = join(app, &t.invite, "Tam", "user-1").await;
    let fight = format!("/tables/{}/encounter", t.id);
    ok(app, As::Dm, "POST", &fight, None).await;
    let path = format!("{fight}/own");
    let vex = own(&t.id, "Vexaline", "char-9");
    let added = ok(app, As::Dm, "POST", &path, Some(vex)).await;
    (t, token, added)
}

#[tokio::test]
async fn players_are_told_only_what_a_monster_shows() {
    let app = host();
    let (t, token, added) = fighting(&app).await;
    let seat = added["seatId"].as_str().unwrap();
    let own_token = added["seatToken"].as_str().unwrap();

    let dm = view(&app, As::Dm, &t).await;
    assert_eq!(dm["npcs"][0]["name"], "Vexaline");
    assert_eq!(dm["members"].as_array().unwrap().len(), 1);
    let vex = fighter(&dm, "Vexaline");
    assert_eq!(vex["hp"], json!({ "current": 28, "max": 28 }));
    assert_eq!((&vex["ac"], &vex["sheetSeat"]), (&json!(16), &json!(seat)));

    // Damage from the list goes to her sheet, and a player sees a word for it.
    let at = format!(
        "/tables/{}/encounter/combatants/{}",
        t.id,
        vex["id"].as_str().unwrap()
    );
    let hurt = json!({ "hp": { "current": 9, "max": 28 } });
    ok(&app, As::Dm, "PATCH", &at, Some(hurt)).await;
    let sheet = format!("/tables/{}/seats/{seat}", t.id);
    let dms = ok(&app, As::Dm, "GET", &sheet, None).await;
    assert_eq!(dms["play"]["hitPoints"]["current"], 9);

    let seen = view(&app, As::Seat(&token), &t).await;
    assert_eq!(
        fighter(&seen, "Vexaline"),
        json!({
            "id": vex["id"], "name": "Vexaline", "initiative": vex["initiative"], "bonus": 2,
            "health": "bloodied",
        })
    );
    assert!(!seen.to_string().contains(seat), "{seen}");
    assert!(seen.get("npcs").is_none());
    let (status, _) = call(&app, As::Seat(&token), "GET", &sheet, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let invite = format!("/join/{}", t.invite);
    assert_eq!(ok(&app, As::Nobody, "GET", &invite, None).await["seats"], 1);

    // Players can't bring or show one, and her own token opens no table.
    let add = format!("/tables/{}/encounter/own", t.id);
    let shown = format!("{sheet}/shown");
    for (method, path, body) in [
        ("POST", &add, own(&t.id, "Ally", "char-8")),
        ("PATCH", &shown, json!({ "shown": true })),
    ] {
        let (status, _) = call(&app, As::Seat(&token), method, path, Some(body)).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
    }
    let table = format!("/tables/{}", t.id);
    let (status, _) = call(&app, As::Seat(own_token), "GET", &table, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    // It does bring the damage back to the sheet open in the DM's browser.
    let pulled = ok(&app, As::Seat(own_token), "GET", "/seat", None).await;
    assert_eq!(pulled["state"]["currentHitPoints"], 9);
}

#[tokio::test]
async fn joins_once_and_only_with_the_websites_word() {
    let app = host();
    let (t, _, added) = fighting(&app).await;
    let add = format!("/tables/{}/encounter/own", t.id);
    let again = own(&t.id, "Vexaline", "char-9");
    let same = ok(&app, As::Dm, "POST", &add, Some(again)).await;
    assert_eq!(same["seatId"], added["seatId"]);
    assert_eq!(same["seatToken"], Value::Null);
    let dm = view(&app, As::Dm, &t).await;
    assert_eq!(
        dm["encounter"]["combatants"].as_array().unwrap().len(),
        2,
        "{dm}"
    );

    let mut forged = own(&t.id, "Ally", "char-8");
    forged["signature"] = json!("00");
    for (body, status) in [
        (forged, StatusCode::FORBIDDEN),
        (own("another", "Ally", "char-8"), StatusCode::FORBIDDEN),
        (json!({ "seatId": "nobody" }), StatusCode::NOT_FOUND),
    ] {
        assert_eq!(call(&app, As::Dm, "POST", &add, Some(body)).await.0, status);
    }

    // The next fight starts without her, and she can be put in it again.
    let fight = format!("/tables/{}/encounter", t.id);
    ok(&app, As::Dm, "DELETE", &fight, None).await;
    ok(&app, As::Dm, "POST", &fight, None).await;
    let dm = view(&app, As::Dm, &t).await;
    assert_eq!(fighter(&dm, "Vexaline"), Value::Null);
    let seat = json!({ "seatId": added["seatId"] });
    ok(&app, As::Dm, "POST", &add, Some(seat)).await;
    assert!(fighter(&view(&app, As::Dm, &t).await, "Vexaline").is_object());

    // Sent away, she leaves the fight too.
    let seat = format!(
        "/tables/{}/seats/{}",
        t.id,
        added["seatId"].as_str().unwrap()
    );
    ok(&app, As::Dm, "DELETE", &seat, None).await;
    let dm = view(&app, As::Dm, &t).await;
    assert_eq!(fighter(&dm, "Vexaline"), Value::Null);
    assert_eq!(dm["npcs"], json!([]));
}

#[tokio::test]
async fn shown_it_is_one_of_the_party() {
    let app = host();
    let (t, token, added) = fighting(&app).await;
    let seat = added["seatId"].as_str().unwrap();
    let scenes = format!("/tables/{}/scenes", t.id);
    let made = ok(
        &app,
        As::Dm,
        "POST",
        &scenes,
        Some(json!({ "name": "Cave" })),
    )
    .await;
    let scene = format!("{scenes}/{}", made["id"].as_str().unwrap());
    let place = json!({ "name": "Vexaline", "x": 2, "y": 2 });
    ok(
        &app,
        As::Dm,
        "POST",
        &format!("{scene}/tokens"),
        Some(place),
    )
    .await;
    // The party's tokens leave hers alone.
    ok(&app, As::Dm, "POST", &format!("{scene}/tokens/party"), None).await;
    let token_seat = |view: &Value| {
        let tokens = view["scene"]["tokens"].as_array().unwrap().clone();
        assert_eq!(tokens.len(), 2, "{view}");
        let hers = tokens.into_iter().find(|t| t["name"] == "Vexaline");
        hers.unwrap()["seatId"].clone()
    };
    assert_eq!(token_seat(&view(&app, As::Dm, &t).await), Value::Null);

    let shown = format!("/tables/{}/seats/{seat}/shown", t.id);
    ok(
        &app,
        As::Dm,
        "PATCH",
        &shown,
        Some(json!({ "shown": true })),
    )
    .await;
    let seen = view(&app, As::Seat(&token), &t).await;
    assert_eq!(seen["members"][1]["name"], "Vexaline");
    assert_eq!(fighter(&seen, "Vexaline")["seatId"], seat);
    assert_eq!(token_seat(&view(&app, As::Dm, &t).await), seat);
    let party = format!("/tables/{}/party", t.id);
    let dm = ok(&app, As::Dm, "GET", &party, None).await;
    assert_eq!(
        (&dm["members"][0]["own"], &dm["members"][1]["own"]),
        (&json!(false), &json!(true))
    );

    ok(
        &app,
        As::Dm,
        "PATCH",
        &shown,
        Some(json!({ "shown": false })),
    )
    .await;
    let seen = view(&app, As::Seat(&token), &t).await;
    assert_eq!(seen["members"].as_array().unwrap().len(), 1);
    assert!(!seen.to_string().contains(seat), "{seen}");
    assert_eq!(token_seat(&view(&app, As::Dm, &t).await), Value::Null);

    // A player's own character is never taken out of their hands.
    let tam = seen["members"][0]["seatId"].as_str().unwrap();
    let theirs = format!("/tables/{}/seats/{tam}/shown", t.id);
    let hide = Some(json!({ "shown": false }));
    let (status, _) = call(&app, As::Dm, "PATCH", &theirs, hide).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stays_hidden_through_a_backup() {
    let host_in = |data: &std::path::Path| {
        let config = Config {
            owner_key_hash: ids::hash(KEY),
            website_secret: Some(SECRET.to_vec()),
            allowed_origins: vec![SITE.into()],
            data_dir: data.to_path_buf(),
        };
        let tables = db::open(&data.join("tables.db")).unwrap();
        app(AppState::new(tables, config))
    };
    let (first, second) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (t, token, _) = fighting(&host_in(first.path())).await;
    let file = first.path().join("night.yukitable");
    backup::export(first.path(), &t.id, &file).unwrap();
    let app = host_in(second.path());
    backup::restore(second.path(), &file, false).unwrap();

    let seen = view(&app, As::Seat(&token), &t).await;
    assert_eq!(seen["members"].as_array().unwrap().len(), 1);
    assert_eq!(view(&app, As::Dm, &t).await["npcs"][0]["name"], "Vexaline");
}

// A TV screen has a seat and no sheet: the DM's list of the party is without it.
#[tokio::test]
async fn a_screen_is_not_one_of_the_party() {
    let app = host();
    let t = table(&app).await;
    let screen = format!("/join/{}/screen", t.invite);
    ok(&app, As::Nobody, "POST", &screen, None).await;
    let party = ok(
        &app,
        As::Dm,
        "GET",
        &format!("/tables/{}/party", t.id),
        None,
    )
    .await;
    assert_eq!(party["members"], json!([]));
}
