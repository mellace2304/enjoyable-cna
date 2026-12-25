// The sequence of play as a strip of icons: what the game is doing now and what comes next.
const ICON = {dice:'M3 3h10v10H3zM6 6h.01M10 10h.01M10 6h.01M6 10h.01',plane:'M8 1.5v13M1.5 9 8 6l6.5 3M5.5 14 8 12.5l2.5 1.5',bomb:'M10 3l3 3M11.5 4.5 10 6M7 5a4.5 4.5 0 1 0 .01 0',
  ship:'M2 9h12l-2 4H4zM5 9V5h6v4M8 5V2',anchor:'M8 5v9M8 5a1.5 1.5 0 1 0-.01 0M3 9c0 3 2 5 5 5s5-2 5-5M5.5 7h5',weather:'M5 7a3 3 0 1 1 5 2M3 12h8a2 2 0 0 0 0-4 3 3 0 0 0-5.5 0A2 2 0 0 0 3 12zM12 2v1.5M15 5h-1.5',
  board:'M4 3h8v11H4zM6 3V1.5h4V3M6 7h4M6 10h4',shield:'M8 1.5 13 4v4c0 3-2 5-5 6.5C5 13 3 11 3 8V4z',swords:'M2.5 2.5 11 11M13.5 2.5 5 11M9.5 13l3.5-3.5M3 9.5 6.5 13M12 12l2 2M4 12l-2 2',
  truck:'M1.5 4h8v7h-8zM9.5 6.5h3l2 2.5v2h-5M4 13a1 1 0 1 0 0-.01M12 13a1 1 0 1 0 0-.01',rail:'M4 2h8v8H4zM4 6h8M6 8h.01M10 8h.01M5 10l-2 4M11 10l2 4M4 12.5h8',wrench:'M13 4.5a3.5 3.5 0 0 1-4.5 4L4 13l-1.5-1.5L7 7a3.5 3.5 0 0 1 4-4.5L9 4.5 11 6.5z',
  eye:'M1.5 8C4 4 12 4 14.5 8 12 12 4 12 1.5 8zM8 10a2 2 0 1 0-.01 0',home:'M2 13h12M4 10l8-6M4 10V6M4 10h4'};
const STEP = { // engine phase: [icon, name, which of your staff handles it]
  InitiativeDetermination:['dice','Initiative'],StrategicAirDesignation:['plane','Strategic air planning'],MaltaAvailabilityDetermination:['shield','Malta: aircraft available'],StrategicMissionAssignment:['bomb','Strategic air missions'],
  MaltaRaid:['bomb','Raid on Malta'],NavalConvoySchedule:['ship','Sea convoys planned','Logistics Commander'],ConvoyResolution:['anchor','Sea convoys sail'],Weather:['weather','Weather'],Organization:['board','Organization and supply','Adjutant'],
  NavalConvoyArrival:['anchor','Sea convoys arrive'],CommonwealthFleet:['ship','Fleet','Rear Area Commander'],LandSupportAir:['plane','Air support','Air Commander'],ReserveDesignation:['shield','Reserves'],
  MovementAndCombat:['swords','Movement and combat','Front-line and Rear Area Commanders'],TruckConvoy:['truck','Truck convoys','Logistics Commander'],CommonwealthRail:['rail','Rail','Logistics Commander'],Repair:['wrench','Repair','Adjutant'],
  Patrol:['eye','Patrols'],StrategicAirReturn:['home','Strategic aircraft return'],AircraftMaintenance:['wrench','Aircraft maintenance','Adjutant']};
const PRE = ['InitiativeDetermination','StrategicAirDesignation','MaltaAvailabilityDetermination','StrategicMissionAssignment','MaltaRaid','NavalConvoySchedule','ConvoyResolution'], POST = ['StrategicAirReturn','AircraftMaintenance'];
const MINE = ['ReserveDesignation','MovementAndCombat','TruckConvoy','CommonwealthRail','Repair','Patrol'], AXIS_ONLY = ['MaltaAvailabilityDetermination','MaltaRaid','NavalConvoySchedule'];

function sequence(clock) { // the whole Game-Turn: [{name, steps: [{phase, side}]}]; side null means both or neither
  const guess = clock.first?.[clock.stage] || Object.values(clock.first || {}).pop(), flip = s => s === 'Axis' ? 'Commonwealth' : 'Axis';
  const stage = n => { const a = clock.first?.[n] || guess || 'Axis', b = flip(a), s = (phase, side = null) => ({phase, side});
    const own = x => MINE.filter(p => p !== 'CommonwealthRail' || x === 'Commonwealth').map(p => s(p, x));
    return {name: `Stage ${n}`, note: clock.first?.[n] ? '' : 'Who moves first is not settled yet.', steps: [s('Weather'), s('Organization', a), s('Organization', b), s('NavalConvoyArrival'), s('CommonwealthFleet', 'Commonwealth'), s('LandSupportAir', a), s('LandSupportAir', b), ...own(a), ...own(b)]}; };
  return [{name: 'Planning', steps: PRE.map(phase => ({phase, side: AXIS_ONLY.includes(phase) ? 'Axis' : null}))}, stage(1), stage(2), stage(3), {name: 'Air recovery', steps: POST.map(phase => ({phase, side: null}))}];
}
function locate(clock, groups) {
  const g = PRE.includes(clock.phase) ? 0 : POST.includes(clock.phase) ? 4 : clock.stage || 1;
  let i = groups[g].steps.findIndex(s => s.phase === clock.phase && (!s.side || s.side === clock.side)); return [g, Math.max(0, i)];
}
const svg = (name, size = 18) => { const s = document.createElementNS('http://www.w3.org/2000/svg', 'svg'), p = document.createElementNS(s.namespaceURI, 'path'); s.setAttribute('viewBox', '0 0 16 16'); s.setAttribute('width', size); s.setAttribute('height', size); s.setAttribute('aria-hidden', 'true'); p.setAttribute('d', ICON[name]); s.append(p); return s; };
let unfolded = null; // a group the player opened himself, besides the current one
function drawClock(box, clock, me) {
  box.hidden = !clock?.phase; if (box.hidden) return;
  const groups = sequence(clock), [g, i] = locate(clock, groups), flat = groups.flatMap((x, n) => x.steps.map((s, k) => ({...s, n, k}))), at = flat.findIndex(s => s.n === g && s.k === i);
  const who = s => !s.side ? '' : s.side === me ? ', yours' : ', the enemy\'s', say = s => STEP[s.phase][1] + who(s);
  const next = flat.slice(at + 1).find(s => STEP[s.phase][2] && s.side !== undefined && (!s.side || s.side === me) && (s.phase !== flat[at].phase || s.side !== flat[at].side));
  const rest = `${say(flat[at])}. ${next ? `Your next step: ${STEP[next.phase][1].toLowerCase()}${next.n !== g ? ` (${groups[next.n].name.toLowerCase()})` : ''}.` : 'The Game-Turn is ending.'}`;
  const tip = el('p', {id: 'stepName', textContent: rest}), show = t => { tip.textContent = t; }, hush = () => show(rest);
  const hint = (e, t) => { e.title = t; e.setAttribute('aria-label', t); e.onmouseenter = e.onfocus = () => show(t); e.onmouseleave = e.onblur = hush; return e; };
  const strip = el('div', {id: 'strip'}, ...groups.map((x, n) => {
    const open = n === g || n === unfolded, state = n < g ? 'done' : n === g ? 'now' : 'next';
    const head = hint(el('button', {type: 'button', className: 'phaseGroup', textContent: x.name, onclick: () => { if (n !== g) { unfolded = open ? null : n; drawClock(box, clock, me); } }}), `${x.name}: ${n < g ? 'over' : n === g ? 'happening now' : 'still to come'}. ${x.note || ''}`.trim());
    head.setAttribute('aria-expanded', open);
    return el('div', {className: `group ${state}${open ? ' open' : ''}`}, head, el('div', {className: 'steps'}, ...x.steps.map((s, k) => {
      const past = n < g || n === g && k < i, now = n === g && k === i, side = !s.side ? '' : s.side === me ? ' own' : ' foe', text = `${x.name}: ${say(s)}${s.side === me && STEP[s.phase][2] ? ` (${STEP[s.phase][2]})` : ''}${now ? ', now' : past ? ', done' : ''}`;
      const b = hint(el(open ? 'button' : 'i', {className: `step${side}${past ? ' done' : now ? ' now' : ''}`}, open ? svg(STEP[s.phase][0]) : null), text); if (open) { b.type = 'button'; b.onclick = () => show(text); } if (now) b.setAttribute('aria-current', 'step'); return b; }))); }));
  const old = box.querySelector('#strip')?.scrollLeft || 0; box.replaceChildren(strip, tip); strip.scrollLeft = old;
  const now = strip.querySelector('.now.step'); if (now && (now.offsetLeft < strip.scrollLeft || now.offsetLeft + 30 > strip.scrollLeft + strip.clientWidth)) strip.scrollLeft = now.offsetLeft - 60;
}
