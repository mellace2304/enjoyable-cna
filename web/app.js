const $ = id => document.getElementById(id);
const el = (tag, props = {}, ...kids) => { const e = Object.assign(document.createElement(tag), props); e.append(...kids.filter(k => k != null)); return e; };
let S = null, agents = new Map(), chosen = null, feedN = 0;
const folded = new Set(JSON.parse(localStorage.getItem('folded') || '[]'));
const map = new DeskMap($('map'), pickHex);

async function api(path, body) {
  const r = await fetch('/api/' + path, body ? {method: 'POST', headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)} : {});
  const d = await r.json(); if (!r.ok) throw new Error(d.error); return d;
}
let toastT; const toast = e => { $('toast').textContent = e.message || e; $('toast').hidden = false; clearTimeout(toastT); toastT = setTimeout(() => $('toast').hidden = true, 6000); };
const PHASE = {NavalConvoySchedule: 'sea convoys', Organization: 'organization', LandSupportAir: 'air support', MovementAndCombat: 'movement and combat', TruckConvoy: 'truck convoys', CommonwealthRail: 'rail', CommonwealthFleet: 'fleet', Repair: 'repair', NavalConvoyArrival: 'convoy arrival', AircraftMaintenance: 'aircraft maintenance'};

let loading = 0, missed = []; // events that arrive while the page is loading are replayed afterwards
async function load() {
  loading++; try { await fresh(); } finally { if (!--loading) missed.splice(0).forEach(hear); }
}
async function fresh() {
  S = await api('state'); agents = new Map(); $('feed').replaceChildren(); feedN = 0; chosen = null;
  if (!S.opts) { $('speak').hidden = true; $('newGame').showModal(); return; }
  $('speak').hidden = false; $('pauseAfter').value = S.pause_after;
  S.agents.forEach(a => agents.set(a.id, a)); map.setMap(S.map); map.board = S.board.own ? S.board : null;
  S.feed.forEach(signal); talk(); tree(); when(); tick(); meter(S.calls); hold(); front(); if (S.over) over(S.over);
}
const near = () => { const b = map.board; if (!b) return []; // the front: own forces near the enemy, plus those enemies
  const d = (a, c) => Math.abs(a[0] - c[0]) + Math.abs(a[1] - c[1]);
  const own = b.own.filter(u => b.enemy.some(e => d(u.at, e.at) < 16)).map(u => u.at); return own.length ? own.concat(b.enemy.map(e => e.at).filter(e => own.some(o => d(o, e) < 16))) : b.own.map(u => u.at); };
const front = () => map.map && map.fit(near());
const tick = () => typeof drawClock === 'function' && drawClock($('clock'), S.clock, S.side); // a server from before the tracker doesn't send it
function when() { const s = S.status; $('when').textContent = s.date ? `${S.side}. ${s.date}. Turn ${s.game_turn} of ${S.opts.turns}${S.clock?.phase ? '' : `, stage ${s.operations_stage}: ${PHASE[s.phase] || s.phase}`}. ${s.weather} weather.` : S.label; }
function meter(c) { $('meter').textContent = c.count ? `${c.count} decisions, ${((c.tokens_in + c.tokens_out) / 1000).toFixed(1)}k tokens${c.failed ? `, ${c.failed} rejected` : ''}` : ''; }
function hold() { $('hold').textContent = S.over ? '' : S.paused || ''; $('toggle').textContent = S.paused ? 'Continue' : 'Pause'; $('send').textContent = S.paused ? 'Send and continue' : 'Interject'; }

const kids = b => [...agents.values()].filter(a => a.boss === b);
const under = id => [agents.get(id), ...kids(id).flatMap(a => under(a.id))].filter(Boolean); // a person and everyone below them
function fold(id) { folded.has(id) ? folded.delete(id) : folded.add(id); localStorage.setItem('folded', JSON.stringify([...folded])); tree(); }
function tree() {
  const box = $('tree'), all = agents.has('commander') ? under('commander') : [], mine = new Set(chosen ? under(chosen).map(a => a.id) : []);
  const row = a => { const below = kids(a.id), shut = folded.has(a.id), busy = shut && under(a.id).some(x => x.status === 'thinking') ? 'thinking' : a.status;
    const open = below.length ? el('button', {type: 'button', className: 'fold', textContent: shut ? '▸' : '▾', onclick: () => fold(a.id)}) : el('span', {className: 'fold'});
    if (below.length) { open.setAttribute('aria-expanded', !shut); open.setAttribute('aria-label', `${shut ? 'Show' : 'Hide'} those under the ${a.title}`); }
    const e = el('button', {className: `agent ${a.rank} ${busy}${chosen === a.id ? ' on' : mine.has(a.id) ? ' under' : ''}`, type: 'button', onclick: () => choose(a.id)},
      el('b', {textContent: a.title}), a.wits !== 'capable' || a.stung ? el('span', {className: 'wits', textContent: a.stung ? `${a.wits}, stung` : a.wits}) : null,
      a.objective ? el('small', {textContent: `${a.task}: ${a.objective}`}) : shut ? el('small', {textContent: `${below.length} under command`}) : null);
    e.setAttribute('aria-pressed', chosen === a.id);
    return [el('div', {className: 'person ' + a.rank}, open, e), ...(shut ? [] : below.flatMap(row))]; };
  box.replaceChildren(...(all.length ? row(agents.get('commander')) : []));
  if (!all.length) box.textContent = 'Your staff will assemble when the game starts.';
  const to = $('to'), v = to.value; to.replaceChildren(...(all.length ? all : [{id: 'commander', title: 'Commander-in-Chief'}]).map(a => el('option', {value: a.id, textContent: a.title}))); to.value = agents.has(v) ? v : 'commander';
  const pos = a => { const u = map.board?.own.find(u => a.units.includes(u.id)); return u && u.at; };
  map.lit = new Set([...mine].flatMap(id => agents.get(id).units)); map.goals = []; map.rings = chosen ? spots(chosen) : [];
  for (const a of agents.values()) { if (chosen && !mine.has(a.id)) continue; const at = a.units.length && pos(a), goal = at && a.objective && goalHex(a.objective); if (goal && goal.join() !== at.join()) map.goals.push([at, goal]); }
  map.draw();
}
function spots(id) { // every hex someone answers for: units, convoys, airfields
  const b = map.board, out = new Map(); if (!b) return [];
  for (const a of under(id)) { const own = new Set(a.units); b.own.filter(u => own.has(u.id)).forEach(u => out.set(u.at.join(), u.at));
    if (a.convoy != null) b.convoys.filter(c => c.id === a.convoy).forEach(c => out.set(c.at.join(), c.at)); (a.places || []).forEach(h => out.set(h.join(), h)); }
  return [...out.values()];
}
const CALIBRE = ['brilliant', 'capable', 'muddled', 'hopeless', 'mixed'];
function goalHex(name) { // "enemy at 2 hexes W of Sollum" isn't a map label; only draw arrows to places we can pin down
  const h = S.map.hexes.find(h => h.label === name.replace(/^(enemy|dump) at /, '')); return h && [h.col, h.row]; }
function choose(id) {
  chosen = chosen === id ? null : id; $('to').value = chosen || 'commander'; tree(); talk(); const a = agents.get(chosen); if (!a) { $('card').hidden = true; return; }
  const at = spots(id); if (at.length) map.fit(at);
  card(a.title, [a.stung && 'Stung by your shouting: one calibre sharper until the stage ends.', a.orders && `Orders: ${a.orders}`, a.objective && `Task: ${a.task}, ${a.objective}`, a.places?.length && `Squadrons at ${a.places.length} airfield${a.places.length > 1 ? 's' : ''}.`, a.report && `Last report: ${a.report}`].filter(Boolean));
  // set what he is by nature: this man, or everyone of his rank
  const set = (label, who, now) => field(label, pick([['', 'choose'], ...CALIBRE], now, v => v && api('wits', {value: v, who}).catch(toast)));
  $('card').append(set('Calibre', a.id, a.nature), ...(a.rank === 'commander' ? [] : [set(a.rank === 'captain' ? 'All four commanders' : 'Every officer', a.rank, '')]));
}
function card(title, lines) { $('card').replaceChildren(el('h2', {textContent: title}), ...lines.map(t => el('p', {textContent: t}))); $('card').hidden = false; }
function pickHex(h) {
  if (!h || !map.board) { $('card').hidden = true; return; }
  const k = h.col + ',' + h.row, is = x => x.at.join() === k, b = map.board, L = [];
  b.own.filter(is).forEach(u => L.push(`${u.name}: strength ${u.toe}, fuel ${u.fuel}, ammo ${u.ammo}, cohesion ${u.cohesion}${u.dry ? ', out of water' : ''}`));
  b.enemy.filter(is).forEach(e => e.units.forEach(u => L.push(`Enemy: ${u.name} (${u.size})`)));
  b.dumps.filter(is).forEach(d => L.push(d.Fuel >= 5e5 ? 'Supply base, unlimited' : `Supply dump: fuel ${d.Fuel}, ammo ${d.Ammo}, stores ${d.Stores}, water ${d.Water}`));
  b.convoys.filter(is).forEach(c => L.push(`Convoy ${c.id + 1}: ${Object.entries(c.cargo).filter(x => x[1]).map(x => x.join(' ')).join(', ') || 'empty'}`));
  card(h.label || `Hex ${k}`, [h.terrain.replace(/([a-z])([A-Z])/g, '$1 $2'), ...L]);
}

const GROUP = {top: ['leader', 'retort', 'plan', 'orders'], after: ['debrief'], fight: ['battle', 'enemy']};
function signal(d) {
  if (d.n < feedN) return; feedN = d.n + 1;
  const name = {leader: 'You to ' + (d.title || 'Commander-in-Chief'), enemy: 'Enemy action', battle: 'Combat', adjutant: 'Adjutant'}[d.kind] || d.title + (d.kind === 'debrief' ? ` to ${d.to === 'leader' ? 'you' : d.to_title}` : '');
  const sub = d.orders || d.tasks, feed = $('feed'), low = feed.scrollHeight - feed.scrollTop - feed.clientHeight < 60;
  const e = el('article', {className: 'signal ' + d.kind}, el('header', {}, el('span', {textContent: name}), el('span', {textContent: d.turn ? `T${d.turn} S${d.stage}` : ''})), el('p', {textContent: d.kind === 'retort' ? `“${d.text}”` : d.text}),
    d.kind === 'retort' ? null : d.reply ? el('p', {textContent: `“${d.reply}”`}) : null, d.next ? el('p', {textContent: d.next}) : null, d.verdict ? el('p', {className: 'verdict ' + d.verdict.split(' ').pop(), textContent: d.verdict[0].toUpperCase() + d.verdict.slice(1)}) : null, d.action ? el('p', {className: 'act', textContent: d.action}) : null,
    sub ? el('details', {}, el('summary', {textContent: 'Orders given'}), el('ul', {}, ...Object.entries(sub).map(([k, v]) => el('li', {textContent: `${k}: ${v}`})))) : null);
  e.d = d; e.hidden = hide(d); feed.append(e); if (low) feed.scrollTop = feed.scrollHeight;
}
// A conversation is what someone says, what is said to them, and the orders that name them.
const heard = (d, a) => d.agent === a.id || d.to === a.id || a.title in (d.tasks || d.orders || {});
const hide = d => { const f = $('filter').value, a = agents.get(chosen); return !!(f && !GROUP[f].includes(d.kind)) || !!(a && !heard(d, a)); };
function talk() {
  const a = agents.get(chosen), feed = $('feed'); [...feed.children].forEach(e => e.hidden = hide(e.d)); feed.scrollTop = feed.scrollHeight;
  $('talk').hidden = !a; if (a) $('talk').replaceChildren(el('span', {textContent: `Only what concerns: ${a.title}`}), el('button', {type: 'button', textContent: 'Show all', onclick: () => choose(chosen)}));
  $('words').placeholder = a && a.id !== 'commander' ? `Speak to: ${a.title}. This overrides their orders once.` : 'Tell your commander what you want, and how. For example: take Sidi Barrani quickly, but keep the infantry divisions supplied.';
}
$('filter').onchange = talk;
function over(r) { S.over = r; hold(); card(r.error ? 'The game stopped' : 'The game is over', r.error ? [r.error] : ['Axis', 'Commonwealth'].map(k => { const s = r.strength_on_map?.[k], v = r.victory_level?.[k]; return `${k}: ${s ? `${s.toe} strength in ${s.units} units` : 'no forces left'}${v && v !== 'None' ? `, ${v.toLowerCase()} victory` : ''}`; })
    .concat(r.victory_level && Object.values(r.victory_level).every(v => v === 'None') ? ['Nobody met their victory conditions.'] : [])); }

function listen() {
  const es = new EventSource('/api/events'); let lost = false;
  es.onerror = () => lost = true; es.onopen = () => { if (lost) { lost = false; load().catch(toast); } };
  es.onmessage = m => hear(JSON.parse(m.data));
}
function hear(e) {
  const {kind, data} = e; if (kind === 'new') return void load().catch(toast); if (loading) return void missed.push(e); if (!S?.opts) return;
  ({dispatch: signal, calls: meter, clock: c => { S.clock = c; later(tick); }, over, paused: p => { S.paused = p; hold(); }, phase: p => { S.status = p; when(); },
      staff: l => { l.forEach(a => agents.set(a.id, a)); tree(); }, agent: a => { agents.set(a.id, a); later(tree); },
      wits: w => { S.wits = w.wits; w.agents.forEach(a => agents.set(a.id, a)); tree(); },
      board: b => { const first = !map.board; S.board = map.board = b.board; S.status = b.status; when(); later(tree); if (first) front(); }}[kind] || (() => {}))(data);
}
const pending = new Set(); const later = f => { if (!pending.has(f)) { pending.add(f); requestAnimationFrame(() => { pending.delete(f); f(); }); } };

$('speak').onsubmit = e => { e.preventDefault(); const text = $('words').value.trim(); if (!text && !S.paused) return;
  api('say', {text, to: $('to').value, go: true}).then(() => $('words').value = '').catch(toast); };
$('words').onkeydown = e => { if (e.key === 'Enter' && !e.shiftKey && !e.isComposing) { e.preventDefault(); $('speak').requestSubmit(); } };
$('toggle').onclick = () => api(S.paused ? 'resume' : 'pause', {}).catch(toast);
$('pauseAfter').onchange = e => api('pause_after', {value: e.target.value}).catch(toast);
$('to').onchange = e => choose(e.target.value === chosen ? null : e.target.value);
$('fit').onclick = front; $('zoomIn').onclick = () => map.zoom(1.3); $('zoomOut').onclick = () => map.zoom(1 / 1.3);
$('openNew').onclick = () => $('newGame').showModal();
$('newGame').onclose = () => { if ($('newGame').returnValue === 'ok') { const f = Object.fromEntries(new FormData($('newGame').querySelector('form'))); f.wits = {commander: f.commander, captain: f.captain, officer: f.officer}; api('new', f).catch(toast); } $('newGame').returnValue = ''; };

// ---- models and providers ----
let cfg; const field = (label, input, wide) => el('label', {className: wide ? 'wide' : ''}, label, input);
const pick = (vals, v, on) => { const s = el('select', {onchange: () => on(s.value)}, ...vals.map(x => { const [value, textContent] = Array.isArray(x) ? x : [x, x]; return el('option', {value, textContent}); })); s.value = v ?? ''; return s; };
const type = (v, on, more = {}) => { const i = el('input', {value: v ?? '', ...more}); i.onchange = () => on(i.value.trim()); return i; };
function staffing() {
  const names = Object.keys(cfg.providers);
  $('ranks').replaceChildren(...Object.entries(cfg.roles).map(([r, role]) => el('div', {className: 'row'}, el('strong', {textContent: {commander: 'Commander-in-Chief', captain: 'Four commanders', officer: 'Officers'}[r]}),
    field('Provider', pick(names, role.provider, v => role.provider = v)), field('Model', type(role.model, v => role.model = v), true),
    el('span', {textContent: 'If that fails'}), field('Provider', pick([['', 'none'], ...names], role.fallback?.provider, v => { role.fallback = v ? {provider: v, model: role.fallback?.model || ''} : null; staffing(); })),
    role.fallback ? field('Model', type(role.fallback.model, v => role.fallback.model = v), true) : null)));
  $('providers').replaceChildren(...names.map(n => { const p = cfg.providers[n]; return el('div', {className: 'row'}, el('strong', {textContent: n}),
    field('Base URL', type(p.base_url, v => p.base_url = v), true), field('Requests at once', type(p.concurrency, v => p.concurrency = +v, {type: 'number', min: 1})),
    field(p.has_key ? 'API key (saved)' : 'API key', type('', v => (cfg.keys ||= {})[n] = v, {type: 'password', autocomplete: 'off', placeholder: p.has_key ? 'unchanged' : 'none'})),
    field('Structured output', pick([['json_schema', 'JSON schema'], ['json_object', 'JSON only'], ['none', 'off']], p.structured, v => p.structured = v)),
    el('button', {type: 'button', textContent: 'List models', onclick: () => test(n)}),
    el('button', {type: 'button', textContent: 'Remove', onclick: () => { delete cfg.providers[n]; staffing(); }})); }));
}
async function test(n) { const note = $('staffingNote'); note.textContent = `Asking ${n}…`;
  try { const {models} = await api('models', {provider: n}); note.textContent = `${n} offers: ${models.join(', ')}`; } catch (e) { note.textContent = `${n} did not answer (${e.message}). Save first if you just changed it.`; } }
$('openStaffing').onclick = async () => { try { cfg = await api('config'); $('staffingNote').textContent = ''; staffing(); $('staffing').showModal(); } catch (e) { toast(e); } };
$('addProvider').onclick = () => { const n = prompt('Name for this provider'); if (n && !cfg.providers[n]) { cfg.providers[n] = {base_url: 'https://', api_key_env: '', concurrency: 2, structured: 'json_schema', extra: {}}; staffing(); } };
$('staffing').onclose = () => { if ($('staffing').returnValue === 'ok') { for (const p of Object.values(cfg.providers)) delete p.has_key; api('config', cfg).catch(toast); } $('staffing').returnValue = ''; };
load().then(listen).catch(toast);
