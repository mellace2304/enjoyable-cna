// The conversation with your staff, the headlines, the army at a glance, and the gentle nudges.
let replyTo = null, chatWith = null; const unread = new Map(), awaiting = new Set(), openNotes = new Set();
const partner = () => $('to').value || 'commander';
const him = () => agents.get(partner()) || {id: 'commander', title: 'Commander-in-Chief', rank: 'commander', wits: ''};
function resetTalk() { replyTo = null; unread.clear(); awaiting.clear(); openNotes.clear(); $('ticker').replaceChildren(); $('words').value = ''; }
function show(t) { tab = t; for (const b of $('tabs').children) b.setAttribute('aria-selected', b.dataset.tab === t); for (const p of ['chat', 'news', 'log']) $(p + 'Pane').hidden = p !== t;
  if (t === 'chat') chat(true); if (t === 'log') $('feed').scrollTop = 1e9; }
$('tabs').onclick = e => e.target.dataset.tab && show(e.target.dataset.tab);

const TAG = {plan: 'The plan', debrief: 'After the stage', fault: 'No contact'};
const EXAMPLES = {Axis: ['Take Sollum and Halfaya Pass, then push along the coast to Sidi Barrani. Keep the infantry supplied.', 'Dig in along the frontier and bleed them. No foolish attacks.', 'Everything forward. I want Sidi Barrani, and I do not care what it costs.'],
  Commonwealth: ['Hold Halfaya while it is cheap, then fall back and keep the armour together for a counter-stroke.', 'Strike first. Drive them out of Sollum before they are ready.', 'Give ground slowly and make them pay for every mile.']};
const SCOLD = ['WHAT WERE YOU THINKING?!', 'THIS IS A DISGRACE! EXPLAIN YOURSELF!', 'MY GRANDMOTHER COULD HAVE DONE BETTER! ON FOOT!', 'I HAVE SEEN CAMELS WITH MORE SENSE THAN YOU!', 'ONE MORE DAY LIKE THIS AND YOU WILL BE COUNTING SAND IN TRIPOLI!'];

const about = (d, a) => d.kind === 'leader' ? d.to === a.id || d.agent === a.id : d.agent === a.id && d.kind !== 'battle' || a.title in (d.tasks || d.orders || {});
function chat(jump) {
  const a = him(), box = $('chat'), items = (S?.feed || []).filter(d => about(d, a)).slice(-120), low = jump === true || chatWith !== a.id || box.scrollHeight - box.scrollTop - box.clientHeight < 90;
  chatWith = a.id; if (tab === 'chat' && !document.hidden && unread.delete(a.id)) later(tree);
  let stage = null; const rows = [];
  for (const d of items) { const s = d.turn ? d.stage ? `Turn ${d.turn}, stage ${d.stage}` : `Turn ${d.turn}, planning` : null; if (s && s !== stage) rows.push(el('p', {className: 'mark', textContent: stage = s})); rows.push(bubble(d, a)); }
  if (!items.length) rows.push(el('p', {className: 'mark', textContent: a.id === 'commander' ? 'You are the supreme leader. Say what you want in your own words; your staff work out the rest.' : 'Nothing said yet.'}));
  if (awaiting.has(a.id)) rows.push(el('p', {className: 'bubble his typing', textContent: `${a.title} is answering…`}));
  box.replaceChildren(...rows); if (low) box.scrollTop = box.scrollHeight;
  quick(items.filter(d => d.agent === a.id && !['leader', 'fault'].includes(d.kind)).pop(), a); mood();
  $('words').placeholder = !S?.directive && !agents.size || !S?.directive ? 'What do you want done, and how?' : a.id === 'commander' ? 'Message your commander: give an order, ask why, or shout' : `Message this ${a.rank}. An order overrides their others once.`;
}
function bubble(d, a) {
  if (d.kind === 'leader') return el('div', {className: 'bubble mine'}, d.about != null ? quote(d.about) : null, el('p', {textContent: d.text}),
    d.taken ? el('button', {type: 'button', className: 'taken', textContent: d.taken === 'order' ? 'Taken as an order' : 'Taken as talk', title: d.taken === 'order' ? 'Not meant as an order? Click to take it back.' : 'Meant as an order? Click to make it one.',
      onclick: () => api('retake', {n: d.n, order: d.taken !== 'order'}).catch(toast)}) : null);
  if (d.agent !== a.id) { const [k, v] = Object.entries(d.tasks || d.orders).find(([k]) => k === a.title); return el('p', {className: 'note', textContent: `Orders from the ${d.title}: ${v}`}); }
  const sub = d.orders || d.tasks, words = d.kind === 'plan' ? d.reply || d.text : d.text, tag = TAG[d.kind] || (d.kind === 'orders' ? a.id === 'air' ? 'Sending out the squadrons' : 'Orders to the officers' : '');
  const more = sub || d.kind === 'plan' && d.reply ? el('details', {open: openNotes.has(d.n), ontoggle: e => e.target.open ? openNotes.add(d.n) : openNotes.delete(d.n)}, el('summary', {textContent: d.kind === 'plan' ? 'The plan in full' : 'Who does what'}),
    d.kind === 'plan' && d.reply ? el('p', {textContent: d.text}) : null, sub ? el('ul', {}, ...Object.entries(sub).map(([k, v]) => el('li', {}, el('b', {textContent: k.replace('Officer, ', '')}), `: ${v}`))) : null) : null;
  return el('div', {className: `bubble his ${d.kind}`}, tag ? el('small', {className: 'tag'}, tag, d.verdict ? el('span', {className: 'verdict ' + d.verdict.split(' ').pop(), textContent: d.verdict}) : null) : null,
    el('p', {textContent: words}), d.next ? el('p', {textContent: d.next}) : null, d.question ? el('p', {className: 'ask', textContent: d.question}) : null, d.action ? el('p', {className: 'act', textContent: d.action}) : null, more,
    el('button', {type: 'button', className: 'reply', textContent: 'Reply', onclick: () => { replyTo = d; replying(); $('words').focus(); }}));
}
const short = t => t.length > 90 ? t.slice(0, 88) + '…' : t;
const quote = n => { const d = S.feed.find(d => d.n === n); return d ? el('p', {className: 'quote', textContent: short(d.question || d.text)}) : null; };
function replying() { $('replying').hidden = !replyTo; if (replyTo) $('replying').replaceChildren(el('span', {textContent: `Replying to: ${short(replyTo.question || replyTo.text)}`}), el('button', {type: 'button', textContent: 'Cancel', onclick: () => { replyTo = null; replying(); }})); }
function quick(d, a) { // answers to the last thing said, one tap each
  const box = $('quick'), b = (textContent, title, on, cls = '') => el('button', {type: 'button', textContent, title, className: cls, onclick: on});
  if (S?.opts && !S.directive && !S.over) { box.replaceChildren(...EXAMPLES[S.side || (S.opts.side === 'axis' ? 'Axis' : 'Commonwealth')].map(t => b(t, 'Use this as a starting point', () => { $('words').value = t; $('words').focus(); }, 'idea'))); return; }
  const answered = d && S.feed.some(x => x.kind === 'leader' && x.agent === a.id && x.n > d.n), busy = awaiting.has(a.id);
  box.replaceChildren(...(!d || busy || S.over ? [] : [...(d.question && !answered ? d.answers.map(t => b(t, 'Give this order', () => say(t, true, d.n), 'answer')) : []),
    b('Why?', 'Ask for their reasons', () => say(d.kind === 'plan' ? 'Why this plan?' : 'Why did you do it that way?', false, d.n)), b('Well done', 'Praise them', () => say('Well done. Keep it up.', false, d.n)),
    b('Scold', 'Shout at them. They decide one calibre sharper until the stage ends.', () => say(SCOLD[Math.floor(Math.random() * SCOLD.length)], false, d.n))]));
}
function mood() { const a = agents.get(partner()); $('mood').textContent = !a ? '' : [a.stung ? `${a.wits}, stung by you` : a.wits, a.status === 'thinking' ? 'thinking' : ''].filter(Boolean).join(' · '); }
function say(text, order, n) {
  const to = partner(), first = !S.directive; replyTo = null; replying(); show('chat');
  return api('say', {text, to, order, about: n ?? null, go: first}).then(() => { if (first) { S.directive = text; hold(); } }).catch(e => { toast(e); throw e; });
}
$('speak').onsubmit = e => { e.preventDefault(); const text = $('words').value.trim(); if (!text || !S?.opts || S.over) return;
  if (!S.directive && partner() !== 'commander') $('to').value = 'commander';
  $('words').value = ''; say(text, undefined, replyTo?.n).catch(() => $('words').value = text); };
function arrived(d) { // something new was said
  if (loading) return;
  if (d.kind === 'leader') { if (agents.has(d.agent)) awaiting.add(d.agent); } else if (['retort', 'fault'].includes(d.kind)) awaiting.delete(d.agent);
  const forYou = d.kind === 'retort' || d.agent === 'commander' && ['plan', 'debrief', 'fault'].includes(d.kind);
  if (forYou && (d.agent !== partner() || tab !== 'chat' || document.hidden)) { unread.set(d.agent, (unread.get(d.agent) || 0) + 1); later(tree); }
  if (d.question) nudge(d.question); if (about(d, him())) later(chat);
}

// ---- headlines ----
const go = h => { if (h.at) map.look(h.at); if (h.agent && agents.has(h.agent) && chosen !== h.agent) { chosen = h.agent; $('to').value = h.agent; tree(); chat(true); if (h.at) map.look(h.at); } };
const line = h => el('button', {type: 'button', className: 'head ' + h.tone, textContent: h.text, title: h.at ? 'Show on the map' : '', onclick: () => go(h)});
function news() {
  const box = $('newsPane'), groups = new Map(); for (const h of S.headlines || []) { const k = `${h.turn}.${h.stage}`; groups.has(k) || groups.set(k, []); groups.get(k).push(h); }
  const said = (t, s) => S.feed.filter(d => d.kind === 'debrief' && d.agent === 'commander' && d.turn === t && d.stage === s).pop();
  const parts = [...groups.values()].reverse().map(hs => { const {turn, stage} = hs[0], d = said(turn, stage), n = t => hs.filter(h => h.tone === t).length;
    return el('section', {}, el('h3', {}, stage ? `Turn ${turn}, stage ${stage}` : `Turn ${turn}, planning`, d ? el('span', {className: 'verdict ' + d.verdict.split(' ').pop(), textContent: d.verdict}) : el('span', {className: 'verdict', textContent: `${n('good')} good, ${n('bad')} bad`})),
      d ? el('p', {textContent: d.text}) : null, ...hs.filter(h => h.tone !== 'plain').map(line),
      n('plain') ? el('details', {open: openNotes.has('h' + turn + stage), ontoggle: e => openNotes[e.target.open ? 'add' : 'delete']('h' + turn + stage)}, el('summary', {textContent: `${n('plain')} minor event${n('plain') > 1 ? 's' : ''}`}), ...hs.filter(h => h.tone === 'plain').map(line)) : null); });
  box.replaceChildren(...(parts.length ? parts : [el('p', {className: 'mark', textContent: 'The events that matter will be listed here, stage by stage: ground won and lost, fights, thirst and deliveries.'})]));
}
function tickerAdd(h) { if (h.tone === 'plain') return; const t = line(h), box = $('ticker'); box.append(t); while (box.children.length > 4) box.firstChild.remove(); setTimeout(() => t.remove(), 14000); }

// ---- the army at a glance ----
let glance = null; // which figure is being shown on the map
function stats() {
  const s = map.board?.stats, box = $('stats'); if (!s) { box.replaceChildren(); return; }
  const chip = (id, label, value, title, on, cls = '') => el(on ? 'button' : 'span', {className: `stat ${cls}${glance === id ? ' on' : ''}`, title, ...(on ? {type: 'button', onclick: on} : {})}, el('small', {textContent: label}), el('b', {textContent: value}));
  const lost = s.stage_start - s.strength, all = s.game_start - s.strength;
  const supply = (id, label, x, what) => x.share == null ? null : chip(id, label, `${x.share}%`, `${x.share}% of your strength has ${what}. Click to see who is short.`, () => shortage(id, label, x.short), x.share < 50 ? 'bad' : x.share < 80 ? 'warn' : '');
  box.replaceChildren(...[chip('strength', 'Strength', `${s.strength}${lost > 0 ? ` (−${lost})` : ''}`, `${lost > 0 ? `${lost} lost this stage, ` : ''}${Math.max(0, all)} lost since the start`, null, lost > 0.05 * s.stage_start ? 'warn' : ''),
    supply('fuel', 'Fuel', s.fuel, 'fuel'), supply('ammo', 'Ammunition', s.ammo, 'ammunition'), supply('water', 'Water', s.water, 'water'),
    s.planes == null ? null : chip('planes', 'Aircraft ready', `${s.ready} of ${s.planes}`, 'Aircraft armed and ready to fly'),
    ...s.places.filter(p => p.holder || p.wanted).slice(0, 5).map(p => chip('p' + p.name, p.name, p.holder === 'ours' ? 'Ours' : p.holder === 'enemy' ? 'Enemy' : 'Empty', `${p.name}: ${p.holder === 'ours' ? 'ours' : p.holder === 'enemy' ? 'held by the enemy' : 'nobody there'}${p.empty && p.holder ? ', though nobody stands there now' : ''}. Click to look.`, () => map.look(p.at), p.holder === 'ours' ? 'own' : p.holder === 'enemy' ? 'foe' : ''))].filter(Boolean));
}
function shortage(id, label, ids) {
  if (glance === id) { glance = null; tree(); stats(); $('card').hidden = true; return; }
  if (chosen) choose(chosen); glance = id; const set = new Set(ids), at = new Map(); map.board.own.filter(u => set.has(u.id)).forEach(u => at.set(u.at.join(), u.at)); map.rings = [...at.values()]; if (map.rings.length) map.fit(map.rings); else map.draw();
  const who = [...agents.values()].filter(a => a.units.some(u => set.has(u))).map(a => a.title.replace('Officer, ', ''));
  card(`${label}: who has none`, who.length ? who : ['Everyone has some.']); stats();
}

// ---- gentle nudges ----
let wants = '', notify = localStorage.getItem('notify') === 'on', sound = null; const title = document.title;
function bell() { $('notify').textContent = `Notify me: ${notify ? 'on' : 'off'}`; $('notify').setAttribute('aria-pressed', notify); }
$('notify').onclick = async () => { notify = !notify; localStorage.setItem('notify', notify ? 'on' : 'off'); bell(); if (notify) { chime(); if (window.Notification && Notification.permission === 'default') await Notification.requestPermission().catch(() => {}); } };
function chime() { try { sound ||= new AudioContext(); sound.resume(); [523, 659].forEach((f, i) => { const o = sound.createOscillator(), g = sound.createGain(), t = sound.currentTime + i * .16; o.frequency.value = f; o.connect(g).connect(sound.destination);
  g.gain.setValueAtTime(0, t); g.gain.linearRampToValueAtTime(.07, t + .03); g.gain.exponentialRampToValueAtTime(.0005, t + .7); o.start(t); o.stop(t + .75); }); } catch { /* no sound on this device */ } }
function nudge(text) { // never a pop-up in the way: a chime, and a desktop notice only if you are looking elsewhere
  document.title = `● ${title}: your commander has a question`; if (!notify || loading) return; chime();
  if (document.hidden && window.Notification?.permission === 'granted') try { const n = new Notification('Your commander needs you', {body: text, tag: 'enjoyable-cna'}); n.onclick = () => { window.focus(); show('chat'); n.close(); }; } catch { /* phones refuse this */ }
}
function attention(why) { if (why && why !== wants) { document.title = `● ${title}: your orders?`; if (S.directive) { const q = S.feed.filter(d => d.question).pop(); nudge(q && q.n >= S.feed.length - 6 ? q.question : why); } } if (!why && !document.hidden) document.title = title; wants = why; }
document.addEventListener('visibilitychange', () => { if (!document.hidden) { if (!wants) document.title = title; if (S?.opts) chat(); } });
bell();
load().then(listen).catch(toast);
