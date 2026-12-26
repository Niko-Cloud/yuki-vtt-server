// The window's page. It asks the app how things are every two seconds and draws that; every
// button is one command to the app.
const { invoke } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);

let latest = null;
let busy = false;
// How many of the app's update popups this window has shown.
let updatesShown = 0;

// The window redraws every two seconds. Text and lists change only when what they say does:
// a rebuilt list would take keyboard focus off its buttons (and drop a click that lands mid
// redraw), and screen readers would read the live parts out again.
function text(id, value) {
  const element = $(id);
  if (element.textContent !== value) element.textContent = value;
}

function list(element, items, build) {
  const key = JSON.stringify(items);
  if (element.dataset.drawn === key) return;
  element.dataset.drawn = key;
  element.replaceChildren(...items.map(build));
}

function draw(status) {
  latest = status;
  const working = status.starting || busy;
  $('dot').setAttribute(
    'class',
    working ? 'dot is-busy' : status.hosting ? 'dot is-on' : 'dot',
  );
  if (status.starting) {
    text('state-title', 'Starting...');
    text('state-note', 'The first start gets the tunnel program, which takes a moment.');
  } else if (status.hosting && status.address) {
    text('state-title', 'Hosting is on');
    text('state-note', `Players can join from the website. ${whoIsHere(status)}`);
  } else if (status.hosting) {
    text('state-title', 'Hosting is on');
    text('state-note', 'Opening the tunnel so players can reach this computer...');
  } else {
    text('state-title', 'Hosting is off');
    text(
      'state-note',
      status.update
        ? 'This version is no longer supported. Update it to host again; your tables are safe here.'
        : status.website
        ? 'Your tables are safe here. Players can join once you start hosting.'
        : 'Connect to your account below, then start hosting.',
    );
  }
  const toggle = $('toggle');
  // The button says why it can't be pressed, rather than only greying out.
  text(
    'toggle',
    status.starting
      ? 'Starting...'
      : status.hosting
        ? 'Stop hosting'
        : status.update
          ? 'Update to host'
          : status.website
            ? 'Start hosting'
            : 'Connect your account first',
  );
  toggle.classList.toggle('is-on', status.hosting);
  toggle.disabled = working || (!status.hosting && !status.website);
  drawUpdate(status);
  // Nobody left to lose the table: a question would only be in the way.
  if (!status.losing && $('stop-ask').open) $('stop-ask').close();
  text('stop-ask-who', status.losing ?? '');

  $('problem').hidden = !status.problem;
  text('problem', status.problem ?? '');

  // How the connection looked once hosting started.
  const connection = status.hosting ? status.connection : null;
  const said = (ok, good, bad) => (ok === null || ok === undefined ? null : ok ? good : bad);
  const parts = connection
    ? [
        said(connection.tunnel, 'players can reach this computer', 'the tunnel isn\'t answering'),
        said(connection.website, 'the website answers', 'the website can\'t be reached'),
        connection.uploadMbps != null ? `upload about ${connection.uploadMbps} Mbit/s` : null,
      ].filter(Boolean)
    : [];
  $('connection').hidden = parts.length === 0;
  text('connection', parts.length ? `Connection: ${parts.join(' · ')}.` : '');
  $('slow').hidden = !connection?.slow;
  text(
    'slow',
    connection?.slow
      ? 'Your upload is slow for hosting: with more than a few players, maps and pictures will ' +
          'come slowly. A wired connection or a quieter network helps.'
      : '',
  );

  drawWifi(status);

  $('waiting-card').hidden = status.requests.length === 0;
  text(
    'waiting-title',
    status.requests.length > 1 ? `Waiting to join (${status.requests.length})` : 'Waiting to join',
  );
  // Phones coming back on the wifi (after the laptop's address changed, say): one click.
  const returning = status.requests.filter((request) => request.wifi);
  $('all-back').hidden = returning.length < 2;
  text('all-back', `Let all ${returning.length} back in`);
  const title = `${returning.map((r) => r.name).join(', ')}: phones that joined before, back on the wifi. New people stay below, one by one.`;
  if ($('all-back').title !== title) $('all-back').title = title;
  list($('waiting'), status.requests, (request) => {
    const row = document.createElement('li');
    row.className = 'request';
    const who = document.createElement('span');
    const name = document.createElement('strong');
    name.textContent = request.name;
    const what = document.createElement('span');
    what.className = 'muted';
    what.textContent = ` ${request.classes || 'No class yet'} · ${request.table}${request.account ? '' : ' · guest'}${request.wifi ? ' · on the wifi' : ''}`;
    who.append(name, what);
    const buttons = document.createElement('span');
    buttons.className = 'row';
    for (const [label, accept] of [['Let in', true], ['Turn away', false]]) {
      const button = document.createElement('button');
      button.type = 'button';
      button.className = accept ? 'button button--main' : 'button';
      button.textContent = label;
      button.addEventListener('click', () =>
        run('answer_request', { tableId: request.tableId, id: request.id, accept }),
      );
      buttons.append(button);
    }
    row.append(who, buttons);
    return row;
  });
  $('offer').hidden = !status.linkOffer;
  text('offer-website', status.linkOffer ?? '');
  $('paired').hidden = !status.website || status.pairing;
  text('website', status.website ?? '');
  $('unpaired').hidden = !!status.website || status.pairing;
  $('by-code').hidden = !!status.website || status.pairing;
  $('pairing').hidden = !status.pairing;
  text('code', status.pairingCode ?? '....-....');

  list($('tables'), status.tables, (table) => {
    const row = document.createElement('li');
    const name = document.createElement('strong');
    name.textContent = table.name;
    const seats = document.createElement('span');
    seats.className = 'muted';
    seats.textContent = `${table.seats} ${table.seats === 1 ? 'player' : 'players'}`;
    const save = document.createElement('button');
    save.type = 'button';
    save.className = 'link';
    save.textContent = 'Back up';
    save.addEventListener('click', () => backUp(table));
    row.append(name, seats, save);
    return row;
  });
  $('no-tables').hidden = status.tables.length > 0;

  const skipped = status.librarySkipped;
  $('library-skipped').hidden = skipped.length === 0;
  text(
    'library-skipped',
    skipped.length === 1
      ? `One file in the picture library couldn't be added: ${skipped[0]}`
      : `${skipped.length} files in the picture library couldn't be added: ${skipped.join('; ')}`,
  );

  $('start-on-open').checked = status.startOnOpen;
  text(
    'tray-note',
    status.hasTray
      ? 'Closing this window keeps the app in the tray. Quit from the tray menu.'
      : 'This system shows no tray icon, so closing this window only minimizes it.',
  );
  text('version', `Version ${status.version} · ${status.dataFolder}`);
}

// The popup for a new version. It opens once each time the app asks for it, over a game too:
// that one can finish, but the next needs the update.
function drawUpdate(status) {
  const popup = $('update');
  if (!status.update) {
    if (popup.open) popup.close();
    return;
  }
  text(
    'update-what',
    status.hosting
      ? `Version ${status.update} is out and you have ${status.version}. This game can go on; update before you host the next one.`
      : `Version ${status.update} is out and you have ${status.version}, which is no longer supported. Update it to host your tables.`,
  );
  if (status.updateShown > updatesShown && !document.querySelector('dialog[open]')) {
    updatesShown = status.updateShown;
    popup.showModal();
  }
}

// What the computer's firewall will do about phones, in plain words, with the command to
// copy where there is one.
function firewallLines(firewall) {
  const box = document.createDocumentFragment();
  const line = (text) => {
    const p = document.createElement('p');
    p.textContent = text;
    box.append(p);
  };
  // A command to copy, put in `into` (the box itself, or a fold in it).
  const command = (text, into = box) => {
    const code = document.createElement('code');
    code.textContent = text;
    const copy = document.createElement('button');
    copy.type = 'button';
    copy.className = 'link';
    copy.textContent = 'Copy';
    copy.addEventListener('click', () => navigator.clipboard?.writeText(text));
    into.append(code, copy);
  };
  if (firewall?.kind === 'linux') {
    line('This computer has a firewall that may stop phones from joining. Let them through, once:');
    // One button first: the app's own command, asking for the password in a window.
    const fix = document.createElement('button');
    fix.type = 'button';
    fix.className = 'button button--main';
    fix.textContent = 'Fix it';
    fix.title = 'Asks for your password in a window, then lets phones on this wifi in';
    fix.addEventListener('click', () => run('fix_firewall'));
    const byHand = document.createElement('details');
    const summary = document.createElement('summary');
    summary.textContent = 'Do it by hand';
    const how = document.createElement('p');
    how.textContent = 'Open a terminal, paste this and press Enter:';
    byHand.append(summary, how);
    command(firewall.commands[0], byHand);
    box.append(fix, byHand);
  } else if (firewall?.kind === 'windows') {
    line(
      firewall.public
        ? "Windows thinks this is a public wifi, so phones can't join. If this is your home " +
            "wifi, set it to Private in Settings. Don't do that on a cafe or hotel wifi."
        : 'Windows may ask if Yuki can use your network. Tick Private networks and press Allow.',
    );
  } else if (firewall?.kind === 'mac') {
    line('macOS may ask to allow incoming connections. Choose Allow.');
  }
  return box;
}

// Who has a table open now. The window knows the names of those who came through the wifi
// table; anyone else is a browser, counted (a player, a TV, or the DM's own tab).
function whoIsHere(status) {
  const known = [...(status.wifi?.onWifi ?? []), ...(status.wifi?.onInternet ?? [])];
  const others = Math.max(0, status.screens - known.length);
  const browsers = (n) => `${n} ${n === 1 ? 'browser' : 'browsers'}`;
  if (known.length) {
    const more = others ? ` and ${others} more ${others === 1 ? 'browser' : 'browsers'}` : '';
    return `At the table: ${known.join(', ')}${more}.`;
  }
  if (!status.screens) return 'Nobody has a table open yet.';
  return `A table is open in ${browsers(status.screens)} (players, a TV or your own).`;
}

function options(select, items, chosen) {
  const before = [...select.options].map((o) => `${o.value}|${o.textContent}`).join();
  const after = items.map(([value, label]) => `${value}|${label}`).join();
  if (before !== after) {
    select.replaceChildren(
      ...items.map(([value, label]) => {
        const option = document.createElement('option');
        option.value = value;
        option.textContent = label;
        return option;
      }),
    );
  }
  if (chosen != null && document.activeElement !== select) select.value = chosen;
}

function drawWifi(status) {
  const wifi = status.wifi;
  $('wifi-card').hidden = !status.hosting;
  if (!status.hosting) return;
  const toggle = $('wifi-toggle');
  text('wifi-toggle', wifi.on ? 'Turn off' : 'Turn on');
  toggle.classList.toggle('is-on', wifi.on);
  toggle.disabled = busy || (!wifi.on && (!wifi.network || !wifi.table));
  $('wifi-about').hidden = wifi.on;

  const many = wifi.networks.length > 1 && !wifi.on;
  $('wifi-network-row').hidden = !many;
  options(
    $('wifi-network'),
    [['', 'Pick one'], ...wifi.networks.map((n) => [n.adapter, `${n.label}, ${n.address}`])],
    wifi.network?.adapter ?? '',
  );
  $('wifi-table-row').hidden = status.tables.length < 2;
  options(
    $('wifi-table'),
    status.tables.map((t) => [t.id, t.name]),
    wifi.table?.id,
  );
  $('wifi-public').hidden = !(wifi.firewall?.kind === 'windows' && wifi.firewall.public);

  $('wifi-open').hidden = !wifi.on;
  if (!wifi.on) return;
  if ($('room-code').dataset.made !== wifi.roomCode) {
    $('room-code').innerHTML = wifi.roomCode ?? '';
    $('room-code').dataset.made = wifi.roomCode ?? '';
    $('tv-code').innerHTML = wifi.tvCode ?? '';
  }
  text('tv-address', wifi.address ?? '');
  const names = (people) => (people.length ? people.join(', ') : 'nobody yet');
  text(
    'wifi-who',
    `On the wifi: ${names(wifi.onWifi)}. Over the internet: ${names(wifi.onInternet)}.`,
  );
  $('wifi-nobody').hidden = !wifi.nobodyYet;
  // Drawn again only when the firewall changes, so an open "Do it by hand" stays open.
  const lines = $('wifi-nobody').querySelector('.firewall-lines');
  const firewall = JSON.stringify(wifi.firewall ?? null);
  if (wifi.nobodyYet && lines.dataset.firewall !== firewall) {
    lines.dataset.firewall = firewall;
    lines.replaceChildren(firewallLines(wifi.firewall));
  }
}

function turnWifiOn() {
  const wifi = latest?.wifi;
  if (!wifi?.network) return;
  if (!wifi.asks) {
    run('wifi_on', { adapter: wifi.network.adapter, atHome: false });
    return;
  }
  $('wifi-home').checked = false;
  $('wifi-notice').querySelector('.firewall-lines').replaceChildren(firewallLines(wifi.firewall));
  $('wifi-notice').showModal();
}

async function refresh() {
  try {
    draw(await invoke('status'));
  } catch (error) {
    $('problem').hidden = false;
    text('problem', String(error));
  }
}

// Runs a command, showing the busy dot meanwhile; a refusal shows as the problem line.
async function run(command, args) {
  busy = true;
  if (latest) draw(latest);
  try {
    await invoke(command, args);
  } catch {
    // The app keeps the reason; the next status shows it.
  }
  busy = false;
  await refresh();
}

function notice(message, bad = false) {
  $('notice').hidden = !message;
  text('notice', message ?? '');
  $('notice').classList.toggle('is-bad', bad);
}

async function backUp(table) {
  try {
    const where = await invoke('backup_table', { id: table.id, name: table.name });
    if (where) notice(`${table.name} is saved in ${where}`);
  } catch (error) {
    notice(`Couldn't back up ${table.name}: ${error}`, true);
  }
}

$('restore').addEventListener('click', async () => {
  try {
    const name = await invoke('restore_table');
    if (name) notice(`${name} is back on this computer.`);
    await refresh();
  } catch (error) {
    notice(`Couldn't restore it: ${error}`, true);
  }
});
$('offer-yes').addEventListener('click', () => run('answer_link', { accept: true }));
$('offer-no').addEventListener('click', () => run('answer_link', { accept: false }));
$('toggle').addEventListener('click', () => {
  if (!latest?.hosting) run('start_hosting');
  else if (latest.losing) $('stop-ask').showModal();
  else run('stop_hosting');
});
$('update-get').addEventListener('click', () => run('open_update'));
$('update-later').addEventListener('click', () => $('update').close());
$('stop-ask-keep').addEventListener('click', () => $('stop-ask').close());
$('stop-ask-go').addEventListener('click', () => {
  $('stop-ask').close();
  run('stop_hosting');
});
$('pair-form').addEventListener('submit', (event) => {
  event.preventDefault();
  localStorage.setItem('website', $('pair-website').value);
  run('pair', { websiteUrl: $('pair-website').value, name: $('pair-name').value });
});
$('unpair').addEventListener('click', () => {
  let site = 'the website';
  try {
    site = new URL(latest?.website ?? '').host;
  } catch {
    // Not a whole address: keep the plain words.
  }
  text('unpair-ask-site', site);
  $('unpair-ask').showModal();
});
$('unpair-ask-keep').addEventListener('click', () => $('unpair-ask').close());
$('unpair-ask-go').addEventListener('click', () => {
  $('unpair-ask').close();
  run('unpair');
});
$('start-on-open').addEventListener('change', (event) =>
  run('set_start_on_open', { on: event.target.checked }),
);
$('folder').addEventListener('click', () => run('open_data_folder'));
$('library').addEventListener('click', () => run('open_library_folder'));
$('backups').addEventListener('click', () => run('open_backups_folder'));

$('wifi-toggle').addEventListener('click', () =>
  latest?.wifi.on ? run('wifi_off') : turnWifiOn(),
);
$('wifi-cancel').addEventListener('click', () => $('wifi-notice').close());
$('wifi-go').addEventListener('click', () => {
  $('wifi-notice').close();
  run('wifi_on', { adapter: latest?.wifi.network?.adapter ?? null, atHome: $('wifi-home').checked });
});
$('wifi-network').addEventListener('change', (event) => {
  if (event.target.value) run('wifi_network', { adapter: event.target.value });
});
$('wifi-table').addEventListener('change', (event) => run('wifi_table', { id: event.target.value }));
$('open-table').addEventListener('click', () => run('wifi_open_table'));
$('table-page').addEventListener('click', () => {
  if (latest?.wifi.table) run('open_table_page', { id: latest.wifi.table.id });
});
$('wifi-signout').addEventListener('click', () => run('wifi_sign_everyone_out'));
$('all-back').addEventListener('click', async () => {
  for (const request of latest?.requests.filter((r) => r.wifi) ?? []) {
    await run('answer_request', { tableId: request.tableId, id: request.id, accept: true });
  }
});
$('wifi-fix').addEventListener('click', () => run('open_network_settings'));

$('pair-website').value = localStorage.getItem('website') ?? '';
refresh();
setInterval(refresh, 2000);
