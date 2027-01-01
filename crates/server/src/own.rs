//! Characters the DM plays: a saved character of theirs, at a seat of its own kind (`npc`). It
//! fights as one of the DM's, and players are never told it has a sheet: they get its name, and
//! its hit points the way the DM shows a monster's. The DM may show it to everyone, and then it
//! is one of the party.

use crate::access::{self, Credentials};
use crate::error::{AppError, Result};
use crate::ids;
use crate::maps;
use crate::play::{self, Seat};
use crate::seats::{self, MOST_SEATS};
use crate::snapshot::{Signed, Snapshot};
use crate::state::AppState;
use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Deserialize;
use serde_json::{Value, json};
use yuki_vtt_rules::encounter::{self, Combatant, Encounter, Hp};
use yuki_vtt_rules::hit_points::TableChange;

/// One the DM brought before, or one the website just signed for this table.
#[derive(Deserialize)]
#[serde(untagged)]
pub enum Own {
    #[serde(rename_all = "camelCase")]
    Seated {
        seat_id: String,
    },
    New(Signed),
}

fn hit_points(snapshot: &Snapshot) -> Option<Hp> {
    let hp = snapshot.hit_points();
    let number = |key: &str| i32::try_from(hp[key].as_i64()?).ok();
    Some(Hp {
        current: number("current")?,
        max: number("max")?,
    })
}

/// The fight with the numbers of the DM's characters in it, as their sheets have them now.
pub(crate) fn with_sheets(fight: &Encounter, npcs: &[Seat]) -> Encounter {
    encounter::with_sheets(fight, |id| {
        let snapshot = &npcs.iter().find(|seat| seat.id == id)?.snapshot;
        let armor_class = snapshot.summary.armor_class;
        Some((
            hit_points(snapshot),
            armor_class.and_then(|ac| i32::try_from(ac).ok()),
        ))
    })
}

/// Sets the hit points of a character the DM plays, as damage or healing on its sheet.
pub(crate) fn set_hit_points(
    db: &Connection,
    table_id: &str,
    seat: &str,
    current: i32,
) -> Result<()> {
    let npcs = play::seats(db, table_id, "npc")?;
    let now = npcs
        .iter()
        .find(|npc| npc.id == seat)
        .and_then(|npc| hit_points(&npc.snapshot));
    let Some(now) = now.filter(|now| now.current != current) else {
        return Ok(());
    };
    let amount = now.current.abs_diff(current).min(999);
    let change = if current < now.current {
        TableChange::Damage { amount }
    } else {
        TableChange::Heal { amount }
    };
    crate::tables::change_seat(db, table_id, seat, &change, false)?;
    Ok(())
}

// The fight going on, if there is one.
fn fight(db: &Connection, table_id: &str) -> Result<Option<Encounter>> {
    let stored: Option<String> = db.query_row(
        "SELECT encounter FROM tables WHERE id = ?1",
        [table_id],
        |row| row.get(0),
    )?;
    Ok(stored.map(|text| serde_json::from_str(&text)).transpose()?)
}

/// Takes a seat away: how many there were to take. Without its sheet a character the DM played
/// has no numbers left to fight with, so it leaves the fight too.
pub fn remove_seat(db: &Connection, table_id: &str, seat: &str) -> Result<usize> {
    let removed = db.execute(
        "DELETE FROM seats WHERE table_id = ?1 AND id = ?2",
        [table_id, seat],
    )?;
    if removed > 0
        && let Some(fight) = fight(db, table_id)?
        && let Some(fighter) = fight
            .combatants
            .iter()
            .find(|c| c.sheet_seat.as_deref() == Some(seat))
    {
        play::save(db, table_id, Some(&encounter::remove(&fight, &fighter.id)))?;
    }
    Ok(removed)
}

// The seat of a character of the DM's, a new one with its token when it had none yet.
fn sit(
    state: &AppState,
    db: &Connection,
    table_id: &str,
    own: Own,
) -> Result<(String, Option<String>)> {
    let signed = match own {
        Own::Seated { seat_id } => return Ok((seat_id, None)),
        Own::New(signed) => signed,
    };
    let secret = state.config.website_secret.as_deref();
    let snapshot = signed.open(secret)?;
    if secret.is_some() {
        snapshot.check_join(table_id, ids::now())?;
        seats::once(db, &signed.signature)?;
    }
    if let Some(character) = &snapshot.character_id {
        let same = |seat: &Seat| seat.snapshot.character_id.as_ref() == Some(character);
        if let Some(seat) = play::seats(db, table_id, "npc")?.into_iter().find(same) {
            return Ok((seat.id, None));
        }
        if play::seats(db, table_id, "character")?.iter().any(same) {
            return Err(AppError::conflict(format!(
                "{} is in the party already",
                snapshot.summary.name
            )));
        }
    }
    let taken: i64 = db.query_row(
        "SELECT COUNT(*) FROM seats WHERE table_id = ?1",
        [table_id],
        |row| row.get(0),
    )?;
    if taken >= MOST_SEATS {
        return Err(AppError::forbidden(format!(
            "The party is full ({MOST_SEATS} seats)"
        )));
    }
    let (seat, token) = (ids::id(), ids::secret());
    db.execute(
        "INSERT INTO seats (id, table_id, token_hash, player_id, snapshot, kind, own, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, 'npc', 1, ?6, ?6)",
        params![seat, table_id, ids::hash(&token), snapshot.player_id, serde_json::to_string(&snapshot)?, ids::now()],
    )?;
    Ok((seat, Some(token)))
}

/// `POST /api/tables/{id}/encounter/own`: a character the DM plays joins the fight, if it isn't
/// in it. A new seat's token comes back once, for the DM's browser to send the sheet's saves.
pub async fn add(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(own): Json<Own>,
) -> Result<Json<Value>> {
    access::runner(&state, &id, &Credentials::from(&headers, None))?;
    let (name, seat, token) = {
        let db = state.db();
        let fight = play::running(&db, &id)?;
        let (seat, token) = sit(&state, &db, &id, own)?;
        let npc = play::seats(&db, &id, "npc")?
            .into_iter()
            .find(|npc| npc.id == seat)
            .ok_or_else(|| AppError::not_found("That character left the party"))?;
        let name = npc.snapshot.summary.name;
        let fighting = |c: &Combatant| c.sheet_seat.as_ref() == Some(&seat);
        if !fight.combatants.iter().any(fighting) {
            let bonus = npc.snapshot.summary.initiative.unwrap_or(0) as i32;
            let initiative = play::d20() + bonus;
            let fighter = Combatant {
                id: format!("npc-{}", ids::id()),
                name: name.clone(),
                initiative,
                bonus,
                seat_id: None,
                sheet_seat: Some(seat.clone()),
                hp: None,
                ac: None,
                health: None,
                effects: vec![],
                moved: None,
            };
            play::save(&db, &id, Some(&encounter::add(&fight, fighter)))?;
            play::log(
                &db,
                &id,
                "system",
                "Table",
                json!({ "text": format!("{name} joins the fight (initiative {initiative}).") }),
                &[],
            )?;
        }
        (name, seat, token)
    };
    state.events.changed(&id);
    Ok(Json(
        json!({ "name": name, "seatId": seat, "seatToken": token }),
    ))
}

#[derive(Deserialize)]
pub struct Shown {
    shown: bool,
}

/// `PATCH /api/tables/{id}/seats/{seat}/shown`: a character of the DM's becomes one of the party
/// for all to see, in the fight and on the maps, or the DM's again.
pub async fn show(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((id, seat)): Path<(String, String)>,
    Json(Shown { shown }): Json<Shown>,
) -> Result<StatusCode> {
    access::runner(&state, &id, &Credentials::from(&headers, None))?;
    {
        let db = state.db();
        let (from, to) = if shown {
            ("npc", "character")
        } else {
            ("character", "npc")
        };
        // Only one the DM brought: a player's character is never taken out of their hands.
        let text: String = db
            .query_row(
                "SELECT snapshot FROM seats WHERE table_id = ?1 AND id = ?2 AND kind = ?3 AND own",
                [&id, &seat, from],
                |row| row.get(0),
            )
            .optional()?
            .ok_or_else(|| AppError::not_found("That isn't a character of the DM's"))?;
        db.execute(
            "UPDATE seats SET kind = ?3, role = 'player', scene_id = NULL WHERE table_id = ?1 AND id = ?2",
            [&id, &seat, to],
        )?;
        if !shown {
            // A phone that was let in to play it while it was shown gets up.
            db.execute("DELETE FROM lan_tokens WHERE seat_id = ?1", [&seat])?;
            db.execute("DELETE FROM lan_claims WHERE seat_id = ?1", [&seat])?;
        }
        // In the fight the DM may have given it another name, and its token goes by that.
        let mut name = serde_json::from_str::<Snapshot>(&text)?.summary.name;
        if let Some(fight) = fight(&db, &id)? {
            let fighter = fight
                .combatants
                .iter()
                .find(|c| c.sheet_seat.as_ref().or(c.seat_id.as_ref()) == Some(&seat));
            if let Some(fighter) = fighter {
                name.clone_from(&fighter.name);
            }
            play::save(
                &db,
                &id,
                Some(&encounter::show_fighter(&fight, &seat, shown)),
            )?;
        }
        tokens_of(&db, &id, &seat, &name, shown)?;
    }
    state.events.changed(&id);
    Ok(StatusCode::NO_CONTENT)
}

// Its token on each map becomes that seat's, or only a name again.
fn tokens_of(db: &Connection, table_id: &str, seat: &str, name: &str, seated: bool) -> Result<()> {
    for scene in maps::list(db, table_id)? {
        let scene = scene["id"].as_str().unwrap_or_default();
        let mut map = maps::load(db, table_id, scene)?;
        let token = map.tokens.iter_mut().find(|t| match &t.seat_id {
            None => seated && t.name == name,
            Some(held) => !seated && held == seat,
        });
        if let Some(token) = token {
            token.seat_id = seated.then(|| seat.to_string());
            maps::store(db, scene, &map)?;
        }
    }
    Ok(())
}
