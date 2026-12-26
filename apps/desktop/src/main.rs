//! The window and tray for Yuki VTT Server. The DM starts and stops hosting here, pairs the
//! host with their account, and sees their tables. Closing the window keeps it in the tray;
//! the game itself is played on the website.

#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, RunEvent, State, WindowEvent, Wry};
use tauri_plugin_deep_link::DeepLinkExt;
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};
use tauri_plugin_opener::OpenerExt;
use yuki_vtt_server::host::{self, Running, TableCard};
use yuki_vtt_server::lan::{self, setup};
use yuki_vtt_server::{cloudflared, secrets, tunnel, update, website};

const PORT: u16 = 4610;
// How often a running app looks for a new version.
const UPDATE_CHECK: std::time::Duration = std::time::Duration::from_secs(60 * 60);

/// What the app keeps while it runs.
struct Shared {
    data: PathBuf,
    /// The host, while it is on.
    running: tokio::sync::Mutex<Option<Running>>,
    /// What the window shows between clicks: a start under way, a pairing code, a problem.
    notes: Mutex<Notes>,
    /// The tray's lines, to reword as things change. None when the system has no tray.
    tray: Mutex<Option<TrayLines>>,
}

#[derive(Default, Clone)]
struct Notes {
    starting: bool,
    pairing_code: Option<String>,
    pairing: bool,
    problem: Option<String>,
    /// The website asked, by a link, to pair this computer: its address and the link's token,
    /// until the DM says yes or no in the window.
    link_offer: Option<(String, String)>,
    /// How the connection looked once hosting started: tunnel, website, upload.
    connection: Option<yuki_vtt_server::connection::Connection>,
    /// The table the wifi table shows the room; the newest when none was picked.
    wifi_table: Option<String>,
    /// The network the DM picked for the wifi when there's more than one.
    wifi_adapter: Option<String>,
    /// The version to update to before hosting again.
    update: Option<String>,
    /// Counts the times the update popup has to show, so the window shows it once for each.
    update_shown: u32,
}

struct TrayLines {
    status: MenuItem<Wry>,
    toggle: MenuItem<Wry>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    hosting: bool,
    starting: bool,
    /// Where players reach the host now; none until the tunnel is up.
    address: Option<String>,
    /// The website this host is paired with.
    website: Option<String>,
    pairing: bool,
    pairing_code: Option<String>,
    problem: Option<String>,
    /// A website asking to pair this computer, waiting for a yes.
    link_offer: Option<String>,
    /// Screens with a table open right now.
    screens: usize,
    /// Who stopping the host would cut off, in a line; none when nobody is on.
    losing: Option<String>,
    connection: Option<yuki_vtt_server::connection::Connection>,
    /// Players waiting for the DM to let them in, at every table.
    requests: Vec<serde_json::Value>,
    tables: Vec<TableCard>,
    data_folder: String,
    /// Files in the picture library folder the host couldn't take, with why.
    library_skipped: Vec<String>,
    start_on_open: bool,
    has_tray: bool,
    version: &'static str,
    /// The version to update to before hosting again; none when this is the latest.
    update: Option<String>,
    update_shown: u32,
    /// The wifi table: the switch, the codes and who is on it.
    wifi: Wifi,
}

#[derive(Serialize, Default)]
#[serde(rename_all = "camelCase")]
struct Wifi {
    on: bool,
    /// Where it listens, like "192.168.1.150:4611": the TV's short address.
    address: Option<String>,
    /// The networks phones could reach this computer on.
    networks: Vec<lan::Network>,
    /// The one it opens on (or is open on); none when the DM has to pick.
    network: Option<lan::Network>,
    /// The safety notice shows before turning on here.
    asks: bool,
    firewall: Option<setup::Firewall>,
    table: Option<TableCard>,
    /// The QR codes, as SVG: the room's, and the TV's.
    room_code: Option<String>,
    tv_code: Option<String>,
    on_wifi: Vec<String>,
    on_internet: Vec<String>,
    /// On a while and no device has reached it.
    nobody_yet: bool,
}

fn qr_svg(text: &str) -> Option<String> {
    let code = qrcode::QrCode::new(text.as_bytes()).ok()?;
    Some(
        code.render::<qrcode::render::svg::Color>()
            .min_dimensions(220, 220)
            .quiet_zone(true)
            .build(),
    )
}

// The table's own invite code on this host, for the room's codes.
fn host_invite(running: &Running, table_id: &str) -> Option<String> {
    running
        .state
        .db()
        .query_row(
            "SELECT invite_token FROM tables WHERE id = ?1",
            [table_id],
            |row| row.get(0),
        )
        .ok()
}

fn wifi_status(
    shared: &Shared,
    running: Option<&Running>,
    notes: &Notes,
    tables: &[TableCard],
) -> Wifi {
    let networks = lan::networks();
    let settings = setup::Settings::load(&shared.data);
    let table = notes
        .wifi_table
        .as_ref()
        .and_then(|id| tables.iter().find(|t| &t.id == id))
        .or(tables.first())
        .cloned();
    let on = running.is_some_and(Running::wifi_on);
    let address = running.and_then(|r| r.state.lan.address());
    let network = match (on, address) {
        (true, Some(address)) => networks
            .iter()
            .find(|n| std::net::IpAddr::V4(n.address) == address.ip())
            .cloned(),
        _ => notes
            .wifi_adapter
            .as_ref()
            .and_then(|a| networks.iter().find(|n| &n.adapter == a))
            .or_else(|| settings.pick(&networks))
            .cloned(),
    };
    let mut wifi = Wifi {
        on,
        address: address.map(|a| a.to_string()),
        asks: network.as_ref().is_none_or(|n| settings.asks_on(n)),
        firewall: network.as_ref().map(|n| setup::firewall(n, lan::PORT)),
        networks,
        network,
        table: table.clone(),
        ..Wifi::default()
    };
    if let (Some(running), Some(address), Some(table)) = (running, address, &table)
        && on
    {
        if let Some(invite) = host_invite(running, &table.id) {
            wifi.room_code = qr_svg(&format!(
                "http://{address}/lan/{}#invite={invite}",
                table.id
            ));
            wifi.tv_code = qr_svg(&format!(
                "http://{address}/lan/{}/screen#invite={invite}",
                table.id
            ));
        }
        for here in running.state.lan.everyone() {
            if here.table_id == table.id {
                if here.wifi {
                    wifi.on_wifi.push(here.name);
                } else {
                    wifi.on_internet.push(here.name);
                }
            }
        }
        wifi.nobody_yet = running.state.lan.nobody_yet();
    }
    wifi
}

// Who would lose the table if the host stopped now: the people it knows by name, and the
// other screens counted.
fn losing(running: &Running) -> Option<String> {
    let mut names: Vec<String> = running
        .state
        .lan
        .everyone()
        .into_iter()
        .map(|here| here.name)
        .collect();
    names.dedup();
    losing_line(&names, running.state.events.listeners())
}

fn losing_line(names: &[String], screens: usize) -> Option<String> {
    let others = screens.saturating_sub(names.len());
    let mut who: Vec<String> = names.to_vec();
    match others {
        0 => {}
        1 if who.is_empty() => who.push("1 screen".into()),
        1 => who.push("1 other screen".into()),
        n if who.is_empty() => who.push(format!("{n} screens")),
        n => who.push(format!("{n} other screens")),
    }
    let (last, rest) = who.split_last()?;
    let all = if rest.is_empty() {
        last.clone()
    } else {
        format!("{} and {last}", rest.join(", "))
    };
    Some(format!("{all} will lose the table."))
}

fn paired_website(shared: &Shared) -> Option<String> {
    website::load(&shared.data)
        .ok()
        .flatten()
        .map(|(site, _)| site)
}

// One small choice kept between runs: whether hosting starts when the app opens.
fn start_on_open(shared: &Shared) -> bool {
    secrets::read(&shared.data.join("start-on-open"))
        .ok()
        .flatten()
        .as_deref()
        != Some("no")
}

fn note(shared: &Shared, change: impl FnOnce(&mut Notes)) {
    change(&mut shared.notes.lock().unwrap_or_else(|p| p.into_inner()));
}

#[tauri::command]
async fn status(shared: State<'_, Shared>) -> Result<Status, String> {
    let running = shared.running.lock().await;
    let notes = shared
        .notes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .clone();
    let tables = host::tables(&shared.data).unwrap_or_default();
    let wifi = wifi_status(&shared, running.as_ref(), &notes, &tables);
    Ok(Status {
        wifi,
        hosting: running.is_some(),
        starting: notes.starting,
        address: running.as_ref().and_then(Running::public_address),
        website: paired_website(&shared),
        pairing: notes.pairing,
        pairing_code: notes.pairing_code,
        problem: notes.problem,
        update: notes.update,
        update_shown: notes.update_shown,
        link_offer: notes.link_offer.map(|(site, _)| site),
        connection: notes.connection,
        screens: running
            .as_ref()
            .map(|r| r.state.events.listeners())
            .unwrap_or(0),
        losing: running.as_ref().and_then(losing),
        requests: running.as_ref().map(waiting).unwrap_or_default(),
        tables,
        data_folder: shared.data.display().to_string(),
        library_skipped: running
            .as_ref()
            .map(|r| {
                r.state
                    .skipped
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .clone()
            })
            .unwrap_or_default(),
        start_on_open: start_on_open(&shared),
        has_tray: shared
            .tray
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .is_some(),
        version: update::VERSION,
    })
}

fn waiting(running: &Running) -> Vec<serde_json::Value> {
    yuki_vtt_server::requests::all_waiting(&running.state.db()).unwrap_or_default()
}

/// The DM lets a waiting player in, or turns them away.
#[tauri::command]
async fn answer_request(
    app: AppHandle,
    table_id: String,
    id: String,
    accept: bool,
) -> Result<(), String> {
    let shared = app.state::<Shared>();
    let running = shared.running.lock().await;
    let Some(host) = running.as_ref() else {
        return Err("Start hosting to answer: the player is waiting on this computer".into());
    };
    yuki_vtt_server::requests::answer(&host.state, &table_id, &id, accept)
        .map_err(|error| error.message)?;
    Ok(())
}

/// Switches hosting on: gets cloudflared the first time, then starts the host with its tunnel.
async fn start(app: &AppHandle) -> Result<(), String> {
    let shared = app.state::<Shared>();
    if shared.running.lock().await.is_some() {
        return Ok(());
    }
    note(&shared, |n| {
        n.starting = true;
        n.problem = None;
    });
    refresh_tray(app, false, None, 0);
    // An old version doesn't host: the window pops up where to get the new one.
    if let Some(latest) = check_update(&shared, true).await {
        note(&shared, |n| n.starting = false);
        refresh_tray(app, false, None, 0);
        show_window(app);
        return Err(update::refusal(&latest));
    }
    let mut running = shared.running.lock().await;
    if running.is_some() {
        note(&shared, |n| n.starting = false);
        return Ok(());
    }
    let started = async {
        if tunnel::find(&shared.data).is_none() {
            cloudflared::download(&shared.data).await?;
        }
        host::start(host::Options {
            data: shared.data.clone(),
            port: PORT,
            tunnel: true,
            origins: vec![],
            pack: None,
        })
        .await
    }
    .await;
    note(&shared, |n| n.starting = false);
    match started {
        Ok(host) => {
            let address = host.address.clone();
            *running = Some(host);
            refresh_tray(app, true, None, 0);
            check_connection(app.clone(), address);
            Ok(())
        }
        Err(problem) => {
            note(&shared, |n| n.problem = Some(problem.clone()));
            refresh_tray(app, false, None, 0);
            Err(problem)
        }
    }
}

// Looks for a new version. The popup shows when one is first seen, and with `always` each
// time (the DM tried to start hosting).
async fn check_update(shared: &Shared, always: bool) -> Option<String> {
    let latest = update::needed(&shared.data).await;
    note(shared, |n| {
        if latest.is_some() && (always || n.update != latest) {
            n.update_shown += 1;
        }
        n.update = latest.clone();
    });
    latest
}

/// The page with the latest installers.
#[tauri::command]
fn open_update(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url(update::DOWNLOAD, None::<&str>)
        .map_err(|error| format!("Couldn't open the browser: {error}"))
}

// Once the tunnel has its address, a look at the tunnel, the website and the upload, for the
// window to show (and warn about a slow upload).
fn check_connection(app: AppHandle, address: Option<tokio::sync::watch::Receiver<Option<String>>>) {
    note(&app.state::<Shared>(), |n| n.connection = None);
    tauri::async_runtime::spawn(async move {
        let mut tunnel = None;
        if let Some(mut address) = address {
            let waited = tokio::time::timeout(std::time::Duration::from_secs(90), async {
                loop {
                    if let Some(url) = address.borrow_and_update().clone() {
                        return Some(url);
                    }
                    if address.changed().await.is_err() {
                        return None;
                    }
                }
            });
            tunnel = waited.await.ok().flatten();
        }
        let shared = app.state::<Shared>();
        let website = paired_website(&shared);
        let found = yuki_vtt_server::connection::check(tunnel.as_deref(), website.as_deref()).await;
        note(&shared, |n| n.connection = Some(found.clone()));
    });
}

async fn stop(app: &AppHandle) {
    let shared = app.state::<Shared>();
    if let Some(host) = shared.running.lock().await.take() {
        host.stop().await;
    }
    refresh_tray(app, false, None, 0);
}

/// Opens the wifi table: on the network the DM picked (or the only one, or last time's), with
/// "I'm at home, don't ask again" kept for that network.
#[tauri::command]
async fn wifi_on(app: AppHandle, adapter: Option<String>, at_home: bool) -> Result<(), String> {
    let shared = app.state::<Shared>();
    let mut running = shared.running.lock().await;
    let Some(host) = running.as_mut() else {
        return Err("Start hosting first".into());
    };
    let networks = lan::networks();
    let mut settings = setup::Settings::load(&shared.data);
    let network = match &adapter {
        Some(adapter) => networks.iter().find(|n| &n.adapter == adapter),
        None => settings.pick(&networks),
    }
    .cloned()
    .ok_or("Pick the network your players are on")?;
    let opened = host.open_wifi(&network.adapter).await;
    if let Err(problem) = &opened {
        note(&shared, |n| n.problem = Some(problem.clone()));
    }
    opened?;
    settings.opened_on(&network, at_home);
    if let Err(error) = settings.save(&shared.data) {
        tracing::warn!("couldn't keep the wifi choice: {error}");
    }
    let table = {
        let notes = shared.notes.lock().unwrap_or_else(|p| p.into_inner());
        notes.wifi_table.clone()
    }
    .or_else(|| {
        host::tables(&shared.data)
            .ok()?
            .first()
            .map(|t| t.id.clone())
    });
    host.state.lan.show(table);
    note(&shared, |n| {
        n.problem = None;
        n.wifi_adapter = Some(network.adapter.clone());
    });
    Ok(())
}

#[tauri::command]
async fn wifi_off(app: AppHandle) -> Result<(), String> {
    let shared = app.state::<Shared>();
    if let Some(host) = shared.running.lock().await.as_mut() {
        host.close_wifi().await;
    }
    Ok(())
}

/// Which network the wifi opens on, when there's more than one.
#[tauri::command]
fn wifi_network(shared: State<'_, Shared>, adapter: String) {
    note(&shared, |n| n.wifi_adapter = Some(adapter));
}

/// Which table the room's codes are for.
#[tauri::command]
async fn wifi_table(shared: State<'_, Shared>, id: String) -> Result<(), String> {
    note(&shared, |n| n.wifi_table = Some(id.clone()));
    if let Some(host) = shared.running.lock().await.as_ref()
        && host.wifi_on()
    {
        host.state.lan.show(Some(id));
    }
    Ok(())
}

/// Opens the wifi table in this computer's browser, signed in as the DM by a one-time code.
#[tauri::command]
async fn wifi_open_table(app: AppHandle) -> Result<(), String> {
    let shared = app.state::<Shared>();
    let running = shared.running.lock().await;
    let host = running.as_ref().ok_or("Start hosting first")?;
    let address = host
        .state
        .lan
        .address()
        .ok_or("Turn on the wifi table first")?;
    let table = {
        let notes = shared.notes.lock().unwrap_or_else(|p| p.into_inner());
        notes.wifi_table.clone()
    }
    .or_else(|| {
        host::tables(&shared.data)
            .ok()?
            .first()
            .map(|t| t.id.clone())
    })
    .ok_or("Make a table on the website first")?;
    let code = host.state.lan.code();
    app.opener()
        .open_url(
            format!("http://{address}/lan/dm#code={code}&party={table}"),
            None::<&str>,
        )
        .map_err(|error| format!("Couldn't open the browser: {error}"))
}

/// Ends every phone's wifi token and the DM's wifi keys.
#[tauri::command]
async fn wifi_sign_everyone_out(app: AppHandle) -> Result<(), String> {
    let shared = app.state::<Shared>();
    if let Some(host) = shared.running.lock().await.as_ref() {
        lan::sign_everyone_out(&host.state).map_err(|error| error.to_string())?;
    }
    Ok(())
}

/// The table's page on the website, where its invite link is, for friends who aren't here.
#[tauri::command]
async fn open_table_page(app: AppHandle, id: String) -> Result<(), String> {
    let shared = app.state::<Shared>();
    let site = paired_website(&shared).ok_or("Connect to your account first")?;
    app.opener()
        .open_url(format!("{site}/party/{id}"), None::<&str>)
        .map_err(|error| format!("Couldn't open the browser: {error}"))
}

/// Windows' network settings, to call the home wifi Private.
#[tauri::command]
fn open_network_settings(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url("ms-settings:network-wifi", None::<&str>)
        .map_err(|error| format!("Couldn't open the settings: {error}"))
}

/// Linux: lets this network's phones through the firewall, with the app's own pkexec command,
/// which asks for the password in a window. Nothing to paste in a terminal mid-game.
#[tauri::command]
async fn fix_firewall(shared: State<'_, Shared>) -> Result<(), String> {
    let command = {
        let running = shared.running.lock().await;
        let notes = shared
            .notes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        let tables = host::tables(&shared.data).unwrap_or_default();
        match wifi_status(&shared, running.as_ref(), &notes, &tables).firewall {
            Some(setup::Firewall::Linux { commands, .. }) => commands.into_iter().nth(1),
            _ => None,
        }
    };
    let Some(command) = command else {
        return Err("There is no firewall here to change.".into());
    };
    let ran = tokio::task::spawn_blocking(move || {
        std::process::Command::new("sh")
            .args(["-c", &command])
            .status()
    })
    .await
    .map_err(|error| error.to_string())?;
    let problem = match ran {
        Ok(status) if status.success() => None,
        // pkexec's own codes: the password window was closed, or there is no polkit agent.
        Ok(status) if status.code() == Some(126) => {
            Some("The firewall wasn't changed: the password window was closed.".to_string())
        }
        Ok(status) if status.code() == Some(127) => Some(
            "This computer can't ask for the password in a window. Use the terminal line under \
             Do it by hand."
                .to_string(),
        ),
        Ok(_) => Some(
            "The firewall wasn't changed. Try the terminal line under Do it by hand.".to_string(),
        ),
        Err(error) => Some(format!("Couldn't change the firewall: {error}")),
    };
    note(&shared, |n| n.problem = problem.clone());
    problem.map_or(Ok(()), Err)
}

#[tauri::command]
async fn start_hosting(app: AppHandle) -> Result<(), String> {
    start(&app).await
}

#[tauri::command]
async fn stop_hosting(app: AppHandle) -> Result<(), String> {
    stop(&app).await;
    Ok(())
}

/// Pairs with the DM's account, like a TV signing in. It answers at once; the window then
/// shows the code to type on the website, and the outcome.
#[tauri::command]
async fn pair(app: AppHandle, website_url: String, name: String) -> Result<(), String> {
    let shared = app.state::<Shared>();
    let Some(site) = website::origin_of(&website_url) else {
        let problem = "The website is an https address like https://yuki.example".to_string();
        note(&shared, |n| n.problem = Some(problem.clone()));
        return Err(problem);
    };
    let key = host::owner_key(&shared.data)
        .map_err(|error| format!("Couldn't keep the DM's key: {error}"))?;
    let name: String = name.trim().chars().take(60).collect();
    let name = if name.is_empty() {
        "My computer".to_string()
    } else {
        name
    };
    note(&shared, |n| {
        n.pairing = true;
        n.pairing_code = None;
        n.problem = None;
    });
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let show = app.clone();
        let outcome = website::pair(&site, &name, &key, move |code| {
            note(&show.state::<Shared>(), |n| {
                n.pairing_code = Some(code.to_string())
            });
        })
        .await;
        paired(&app, outcome).await;
    });
    Ok(())
}

// After pairing, by code or by link: keeps it, and starts hosting so the website sees the
// computer at once. A host that was on starts again, to trust the website.
async fn paired(app: &AppHandle, outcome: Result<website::Paired, String>) {
    let shared = app.state::<Shared>();
    let outcome = outcome.and_then(|paired| {
        website::save(&shared.data, &paired)
            .map_err(|error| format!("Couldn't keep the pairing: {error}"))
    });
    note(&shared, |n| {
        n.pairing = false;
        n.pairing_code = None;
        n.problem = outcome.as_ref().err().cloned();
    });
    if outcome.is_ok() {
        stop(app).await;
        let _ = start(app).await;
    }
}

fn computer_name() -> String {
    let name = std::env::var("HOSTNAME")
        .or_else(|_| std::env::var("COMPUTERNAME"))
        .unwrap_or_else(|_| "My computer".into());
    name.trim().chars().take(60).collect()
}

/// What a `yukivtt://` link asks for, from the website's buttons. Any page could open such a
/// link, so the app asks the DM first: pairing in the window, starting in a small dialog.
fn handle_link(app: &AppHandle, url: &str) {
    let Some(link) = website::read_link(url) else {
        tracing::warn!("ignored a link the app doesn't know: {url}");
        return;
    };
    // The pairing token is a secret: only what the link is for goes in the log.
    match &link {
        website::Link::Start => tracing::info!("opened by a link to start hosting"),
        website::Link::Pair { website, .. } => {
            tracing::info!("opened by a link to pair with {website}")
        }
    }
    let shared = app.state::<Shared>();
    match link {
        website::Link::Start => {
            if paired_website(&shared).is_none() {
                note(&shared, |n| {
                    n.problem = Some("Connect this computer to your account first: Settings > My hosts on the website".into())
                });
                show_window(app);
                return;
            }
            let app = app.clone();
            tauri::async_runtime::spawn(async move {
                if app.state::<Shared>().running.lock().await.is_some() {
                    return;
                }
                let ask = app
                    .dialog()
                    .message("A website asks to start hosting your tables on this computer.")
                    .title("Start hosting?")
                    .buttons(MessageDialogButtons::OkCancelCustom(
                        "Start hosting".into(),
                        "Not now".into(),
                    ));
                let yes = tauri::async_runtime::spawn_blocking(move || ask.blocking_show())
                    .await
                    .unwrap_or(false);
                if yes && start(&app).await.is_err() {
                    show_window(&app);
                }
            });
        }
        website::Link::Pair { website, token } => {
            note(&shared, |n| {
                n.link_offer = Some((website, token));
                n.problem = None;
            });
            show_window(app);
        }
    }
}

/// The DM's answer to a website asking, by a link, to pair this computer.
#[tauri::command]
async fn answer_link(app: AppHandle, accept: bool) -> Result<(), String> {
    let shared = app.state::<Shared>();
    let offer = shared
        .notes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .link_offer
        .take();
    let Some((site, token)) = offer else {
        return Ok(());
    };
    if !accept {
        return Ok(());
    }
    let key = host::owner_key(&shared.data)
        .map_err(|error| format!("Couldn't keep the DM's key: {error}"))?;
    note(&shared, |n| {
        n.pairing = true;
        n.problem = None;
    });
    let outcome = website::pair_with_link(&site, &token, &computer_name(), &key).await;
    paired(&app, outcome).await;
    Ok(())
}

/// Saves one table in a file the DM picks.
#[tauri::command]
async fn backup_table(app: AppHandle, id: String, name: String) -> Result<Option<String>, String> {
    let data = app.state::<Shared>().data.clone();
    let suggested: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == ' ' {
                c
            } else {
                '-'
            }
        })
        .collect();
    let dialog = app
        .dialog()
        .file()
        .add_filter("Table backup", &["yukitable"])
        .set_file_name(format!("{}.yukitable", suggested.trim()));
    let picked = tauri::async_runtime::spawn_blocking(move || dialog.blocking_save_file())
        .await
        .map_err(|e| e.to_string())?;
    let Some(path) = picked.and_then(|file| file.into_path().ok()) else {
        return Ok(None);
    };
    let saved = path.clone();
    tauri::async_runtime::spawn_blocking(move || {
        yuki_vtt_server::backup::export(&data, &id, &saved)
    })
    .await
    .map_err(|e| e.to_string())??;
    Ok(Some(path.display().to_string()))
}

/// Brings a table back from a backup file. A table already here is replaced only after the DM
/// says so.
#[tauri::command]
async fn restore_table(app: AppHandle) -> Result<Option<String>, String> {
    let data = app.state::<Shared>().data.clone();
    let dialog = app
        .dialog()
        .file()
        .add_filter("Table backup", &["yukitable"]);
    let picked = tauri::async_runtime::spawn_blocking(move || dialog.blocking_pick_file())
        .await
        .map_err(|e| e.to_string())?;
    let Some(path) = picked.and_then(|file| file.into_path().ok()) else {
        return Ok(None);
    };
    let attempt = |replace: bool| {
        let (data, path) = (data.clone(), path.clone());
        tauri::async_runtime::spawn_blocking(move || {
            yuki_vtt_server::backup::restore(&data, &path, replace)
        })
    };
    match attempt(false).await.map_err(|e| e.to_string())? {
        Ok((_, name)) => Ok(Some(name)),
        Err(problem) if problem.ends_with("is already on this computer") => {
            let ask = app
                .dialog()
                .message(format!(
                    "{problem}. Put the backup in its place? What the table has now is lost."
                ))
                .title("Replace the table?")
                .buttons(MessageDialogButtons::OkCancelCustom(
                    "Replace".into(),
                    "Keep it".into(),
                ));
            let replace = tauri::async_runtime::spawn_blocking(move || ask.blocking_show())
                .await
                .map_err(|e| e.to_string())?;
            if !replace {
                return Ok(None);
            }
            attempt(true)
                .await
                .map_err(|e| e.to_string())?
                .map(|(_, name)| Some(name))
        }
        Err(problem) => Err(problem),
    }
}

/// Forgets the website. The tables stay; nobody can reach them until the host is paired again.
#[tauri::command]
async fn unpair(app: AppHandle) -> Result<(), String> {
    stop(&app).await;
    let shared = app.state::<Shared>();
    for file in ["website", "host-key", "website-secret"] {
        let _ = std::fs::remove_file(shared.data.join(file));
    }
    Ok(())
}

#[tauri::command]
fn set_start_on_open(shared: State<'_, Shared>, on: bool) -> Result<(), String> {
    secrets::write(
        &shared.data.join("start-on-open"),
        if on { "yes" } else { "no" },
    )
    .map_err(|error| format!("Couldn't keep that choice: {error}"))
}

/// The copies the host keeps of each table, every twenty minutes while it changes.
#[tauri::command]
fn open_backups_folder(app: AppHandle, shared: State<'_, Shared>) -> Result<(), String> {
    let copies = yuki_vtt_server::backup::copies_folder(&shared.data);
    std::fs::create_dir_all(&copies)
        .map_err(|error| format!("Couldn't make the backups folder: {error}"))?;
    app.opener()
        .open_path(copies.display().to_string(), None::<&str>)
        .map_err(|error| format!("Couldn't open the folder: {error}"))
}

/// The picture library, as folders: Tokens, Props, Handouts, Music and Maps.
#[tauri::command]
fn open_library_folder(app: AppHandle, shared: State<'_, Shared>) -> Result<(), String> {
    let library = yuki_vtt_server::library::root(&shared.data);
    std::fs::create_dir_all(&library)
        .map_err(|error| format!("Couldn't make the picture library folder: {error}"))?;
    app.opener()
        .open_path(library.display().to_string(), None::<&str>)
        .map_err(|error| format!("Couldn't open the folder: {error}"))
}

#[tauri::command]
fn open_data_folder(app: AppHandle, shared: State<'_, Shared>) -> Result<(), String> {
    app.opener()
        .open_path(shared.data.display().to_string(), None::<&str>)
        .map_err(|error| format!("Couldn't open the folder: {error}"))
}

/// The link entry the deep-link plugin writes quotes the program's path, which the desktop
/// spec allows but `xdg-open` can't read outside GNOME and KDE (it then hands the link to the
/// browser). Chrome opens links through `xdg-open`, so the entry gets a plain path: the program
/// itself, or a shortcut to it in the data folder when its own path has spaces (an AppImage
/// kept as downloaded).
#[cfg(target_os = "linux")]
fn plain_link_entry(data: &std::path::Path) {
    let Some(home) = std::env::var_os("HOME") else {
        return;
    };
    let entry = std::path::PathBuf::from(home)
        .join(".local/share/applications/yuki-vtt-server-desktop-handler.desktop");
    let Ok(text) = std::fs::read_to_string(&entry) else {
        return;
    };
    // An AppImage runs from a temporary mount; the file itself is what to start next time.
    let program = std::env::var_os("APPIMAGE")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::current_exe().ok());
    let Some(program) = program else { return };
    let program = if program.to_string_lossy().contains(char::is_whitespace) {
        let shortcut = data.join("yuki-vtt-server-desktop");
        let _ = std::fs::remove_file(&shortcut);
        if std::os::unix::fs::symlink(&program, &shortcut).is_err()
            || shortcut.to_string_lossy().contains(char::is_whitespace)
        {
            return;
        }
        shortcut
    } else {
        program
    };
    let plain = format!("Exec={} %u", program.display());
    let fixed: Vec<String> = text
        .lines()
        .map(|line| {
            if line.starts_with("Exec=") {
                plain.clone()
            } else {
                line.to_string()
            }
        })
        .collect();
    let fixed = fixed.join("\n") + "\n";
    if fixed != text {
        let _ = std::fs::write(&entry, fixed);
    }
}

fn show_window(app: &AppHandle) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

// The tray's two lines: what the host is doing, and the switch.
fn refresh_tray(app: &AppHandle, hosting: bool, address: Option<&str>, waiting: usize) {
    let shared = app.state::<Shared>();
    let starting = shared
        .notes
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .starting;
    let lines = shared.tray.lock().unwrap_or_else(|p| p.into_inner());
    let Some(lines) = lines.as_ref() else { return };
    let status = match (hosting, starting, address) {
        (_, true, _) => "Starting...".to_string(),
        (true, _, _) if waiting == 1 => "Hosting: on, 1 player waiting to join".to_string(),
        (true, _, _) if waiting > 1 => format!("Hosting: on, {waiting} players waiting to join"),
        (true, _, Some(_)) => "Hosting: on, players can join".to_string(),
        (true, _, None) => "Hosting: on, opening the tunnel...".to_string(),
        _ => "Hosting: off".to_string(),
    };
    if let Some(icon) = app.tray_by_id("main") {
        let _ = icon.set_tooltip(Some(format!("Yuki VTT Server: {status}")));
    }
    let _ = lines.status.set_text(status);
    let _ = lines.toggle.set_text(if hosting {
        "Stop hosting"
    } else {
        "Start hosting"
    });
    let _ = lines.toggle.set_enabled(!starting);
}

// Someone opened the invite link: the DM hears about it even with the window shut.
fn notify_request(app: &AppHandle, request: &serde_json::Value) {
    use tauri_plugin_notification::NotificationExt;
    let who = request["name"].as_str().unwrap_or("Someone");
    let classes = request["classes"].as_str().filter(|c| !c.is_empty());
    let table = request["table"].as_str().unwrap_or("your table");
    let character = classes.map(|c| format!(" ({c})")).unwrap_or_default();
    let shown = app
        .notification()
        .builder()
        .title(format!("{who} wants to join {table}"))
        .body(format!(
            "{who}{character} is waiting. Open Yuki VTT Server, or your DM page, to let them in."
        ))
        .show();
    if let Err(error) = shown {
        tracing::warn!("couldn't show a notification: {error}");
    }
}

fn build_tray(app: &AppHandle) -> tauri::Result<TrayLines> {
    let open = MenuItem::with_id(app, "open", "Open Yuki VTT Server", true, None::<&str>)?;
    let status = MenuItem::with_id(app, "status", "Hosting: off", false, None::<&str>)?;
    let toggle = MenuItem::with_id(app, "toggle", "Start hosting", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let line = PredefinedMenuItem::separator(app)?;
    let menu = Menu::with_items(app, &[&status, &toggle, &line, &open, &quit])?;
    let mut tray = TrayIconBuilder::with_id("main")
        .tooltip("Yuki VTT Server")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id().as_ref() {
            "open" => show_window(app),
            "toggle" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    let on = app.state::<Shared>().running.lock().await.is_some();
                    if on {
                        if stop_asked(&app, "Stop hosting").await {
                            stop(&app).await;
                        }
                    } else if start(&app).await.is_err() {
                        // The window says what went wrong.
                        show_window(&app);
                    }
                });
            }
            "quit" => {
                let app = app.clone();
                tauri::async_runtime::spawn(async move {
                    if stop_asked(&app, "Quit").await {
                        quit_app(&app);
                    }
                });
            }
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_window(tray.app_handle());
            }
        });
    if let Some(icon) = app.default_window_icon() {
        tray = tray.icon(icon.clone());
    }
    tray.build(app)?;
    Ok(TrayLines { status, toggle })
}

// Stopping from the tray while people are on asks first, as the window does: one stray
// click would end the night for everyone.
async fn stop_asked(app: &AppHandle, action: &str) -> bool {
    let line = {
        let shared = app.state::<Shared>();
        let running = shared.running.lock().await;
        running.as_ref().and_then(losing)
    };
    let Some(line) = line else { return true };
    let ask = app
        .dialog()
        .message(format!(
            "{line} Their screens stay where they are and come back when you host again."
        ))
        .title(format!("{action} while people are playing?"))
        .buttons(MessageDialogButtons::OkCancelCustom(
            action.into(),
            "Keep hosting".into(),
        ));
    tauri::async_runtime::spawn_blocking(move || ask.blocking_show())
        .await
        .unwrap_or(false)
}

// Quitting switches the host off first, so the tunnel never outlives the app.
fn quit_app(app: &AppHandle) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        stop(&app).await;
        app.exit(0);
    });
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let app = tauri::Builder::default()
        // Opening the app again shows the one that is running; a yukivtt:// link opened while
        // it runs reaches it the same way (and the deep-link plugin hands it over).
        .plugin(tauri_plugin_single_instance::init(|app, argv, _| {
            if !argv.iter().any(|arg| arg.starts_with("yukivtt://")) {
                show_window(app)
            }
        }))
        .plugin(tauri_plugin_deep_link::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_notification::init())
        .plugin(tauri_plugin_opener::init())
        .invoke_handler(tauri::generate_handler![
            status,
            start_hosting,
            stop_hosting,
            pair,
            unpair,
            set_start_on_open,
            open_data_folder,
            open_library_folder,
            open_backups_folder,
            answer_link,
            answer_request,
            backup_table,
            restore_table,
            wifi_on,
            wifi_off,
            wifi_network,
            wifi_table,
            wifi_open_table,
            wifi_sign_everyone_out,
            open_table_page,
            open_update,
            open_network_settings,
            fix_firewall
        ])
        .setup(|app| {
            let data = app.path().app_data_dir()?;
            std::fs::create_dir_all(&data)?;
            app.manage(Shared {
                data,
                running: tokio::sync::Mutex::new(None),
                notes: Mutex::default(),
                tray: Mutex::new(None),
            });
            let handle = app.handle().clone();
            // The website's buttons open yukivtt:// links. Installers register the scheme;
            // registering here too covers the AppImage and running from the source.
            #[cfg(any(target_os = "linux", windows))]
            if let Err(error) = app.deep_link().register_all() {
                tracing::warn!("couldn't register yukivtt:// links: {error}");
            }
            #[cfg(target_os = "linux")]
            if let Ok(data) = app.path().app_data_dir() {
                plain_link_entry(&data);
            }
            {
                let links = handle.clone();
                app.deep_link().on_open_url(move |event| {
                    for url in event.urls() {
                        handle_link(&links, url.as_str());
                    }
                });
            }
            // The app may have been started by a link.
            if let Ok(Some(urls)) = app.deep_link().get_current() {
                for url in urls {
                    handle_link(&handle, url.as_str());
                }
            }
            // Some Linux desktops have no tray (or lack its library, which fails loudly):
            // the app then works from its window alone.
            let tray =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| build_tray(&handle)));
            match tray {
                Ok(Ok(lines)) => {
                    *handle
                        .state::<Shared>()
                        .tray
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Some(lines)
                }
                Ok(Err(error)) => tracing::warn!("no tray icon: {error}"),
                Err(_) => tracing::warn!("no tray icon: this system has no tray library"),
            }
            // The system telling the app to stop (a plain kill, shutting down) is a quit too.
            #[cfg(unix)]
            {
                let handle = handle.clone();
                tauri::async_runtime::spawn(async move {
                    use tokio::signal::unix::{SignalKind, signal};
                    let (Ok(mut terminate), Ok(mut interrupt)) = (
                        signal(SignalKind::terminate()),
                        signal(SignalKind::interrupt()),
                    ) else {
                        return;
                    };
                    tokio::select! {
                        _ = terminate.recv() => {}
                        _ = interrupt.recv() => {}
                    }
                    quit_app(&handle);
                });
            }
            // A new version may come out while the app runs. A game going on isn't stopped: the
            // popup only says to update before the next one.
            let updates = handle.clone();
            tauri::async_runtime::spawn(async move {
                loop {
                    let shared = updates.state::<Shared>();
                    check_update(&shared, false).await;
                    tokio::time::sleep(UPDATE_CHECK).await;
                }
            });
            tauri::async_runtime::spawn(async move {
                let shared = handle.state::<Shared>();
                if paired_website(&shared).is_some() && start_on_open(&shared) {
                    let _ = start(&handle).await;
                }
                // The tray follows the tunnel as its address comes and goes, and says when
                // someone waits to join; each new one also gets a notification.
                let mut told: std::collections::HashSet<String> = Default::default();
                loop {
                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                    let (hosting, address, requests) = {
                        let running = shared.running.lock().await;
                        (
                            running.is_some(),
                            running.as_ref().and_then(Running::public_address),
                            running.as_ref().map(waiting).unwrap_or_default(),
                        )
                    };
                    refresh_tray(&handle, hosting, address.as_deref(), requests.len());
                    // The count in the window's title too, seen in the taskbar.
                    if let Some(window) = handle.get_webview_window("main") {
                        let title = match requests.len() {
                            0 => "Yuki VTT Server".to_string(),
                            n => format!("({n}) Yuki VTT Server"),
                        };
                        if window.title().ok().as_deref() != Some(title.as_str()) {
                            let _ = window.set_title(&title);
                        }
                    }
                    for request in &requests {
                        let id = request["id"].as_str().unwrap_or_default().to_string();
                        if told.insert(id) {
                            notify_request(&handle, request);
                        }
                    }
                    told.retain(|id| requests.iter().any(|r| r["id"] == id.as_str()));
                }
            });
            Ok(())
        })
        .on_window_event(|window, event| {
            // Closing the window keeps the host going in the tray. Without a tray the window
            // is the only way back, so it only minimizes.
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let has_tray = window
                    .state::<Shared>()
                    .tray
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .is_some();
                let _ = if has_tray {
                    window.hide()
                } else {
                    window.minimize()
                };
            }
        })
        .build(tauri::generate_context!())
        .expect("Yuki VTT Server couldn't start");
    app.run(|app, event| {
        // The system asking the app to go (logging out, say) stops the host too.
        if let RunEvent::ExitRequested {
            code: None, api, ..
        } = &event
        {
            api.prevent_exit();
            quit_app(app);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::losing_line;

    #[test]
    fn says_who_would_lose_the_table() {
        let names = |all: &[&str]| all.iter().map(|n| n.to_string()).collect::<Vec<_>>();
        assert_eq!(losing_line(&[], 0), None);
        assert_eq!(
            losing_line(&[], 1).unwrap(),
            "1 screen will lose the table."
        );
        assert_eq!(
            losing_line(&[], 3).unwrap(),
            "3 screens will lose the table."
        );
        assert_eq!(
            losing_line(&names(&["Mira", "Jo"]), 3).unwrap(),
            "Mira, Jo and 1 other screen will lose the table."
        );
        assert_eq!(
            losing_line(&names(&["Mira", "Jo"]), 2).unwrap(),
            "Mira and Jo will lose the table."
        );
        assert_eq!(
            losing_line(&names(&["Mira"]), 0).unwrap(),
            "Mira will lose the table."
        );
        assert_eq!(
            losing_line(&names(&["Mira"]), 4).unwrap(),
            "Mira and 3 other screens will lose the table."
        );
    }
}
