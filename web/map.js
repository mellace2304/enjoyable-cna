// Draws the hex map and counters on a canvas. Pointy-top hexes; rows count northward.
const GROUND = {Clear:'#c9a566',Desert:'#d9bb7c',Rough:'#b08a55',SandGravel:'#c2a878',Delta:'#8fa65c',Sea:'#2f6579',SaltMarsh:'#a3aa94',Mountain:'#8a6a47',Swamp:'#7c9170',MajorCity:'#83736a',HeavyVegetation:'#7d9150'};
const EDGE = {Road:['#6e2f1d',2.4],Track:['#8d6440',1],Railroad:['#2b2b2b',1.6]}, SIDE = {Escarpment:'#5f4226',MajorRiver:'#2f6579',MinorRiver:'#4a8396'};
const R3 = Math.sqrt(3);
class DeskMap {
  constructor(canvas, onPick) {
    this.c = canvas; this.g = canvas.getContext('2d'); this.onPick = onPick;
    this.s = 14; this.ox = 0; this.oy = 0; this.board = null; this.lit = new Set(); this.goals = []; this.rings = [];
    new ResizeObserver(() => this.draw()).observe(canvas);
    let drag = null;
    canvas.onpointerdown = e => { drag = {x: e.clientX, y: e.clientY, ox: this.ox, oy: this.oy, moved: false}; canvas.setPointerCapture(e.pointerId); };
    canvas.onpointermove = e => { if (!drag) return; const dx = e.clientX - drag.x, dy = e.clientY - drag.y;
      if (Math.abs(dx) + Math.abs(dy) > 4) drag.moved = true; if (drag.moved) { this.ox = drag.ox + dx; this.oy = drag.oy + dy; this.draw(); } };
    canvas.onpointerup = e => { if (drag && !drag.moved) this.pick(e.offsetX, e.offsetY); drag = null; };
    canvas.onwheel = e => { e.preventDefault(); this.zoom(e.deltaY < 0 ? 1.15 : 1 / 1.15, e.offsetX, e.offsetY); };
    canvas.onkeydown = e => { const d = {ArrowLeft:[60,0],ArrowRight:[-60,0],ArrowUp:[0,60],ArrowDown:[0,-60]}[e.key];
      if (d) { e.preventDefault(); this.ox += d[0]; this.oy += d[1]; this.draw(); } };
  }
  world([c, r]) { return [(c - (r & 1) / 2) * R3, -r * 1.5]; }
  xy(h) { const [x, y] = this.world(h); return [x * this.s + this.ox, y * this.s + this.oy]; }
  setMap(m) { this.map = m; this.at = new Map(m.hexes.map(h => [h.col + ',' + h.row, h])); }
  zoom(f, x = this.c.clientWidth / 2, y = this.c.clientHeight / 2) {
    const s = Math.min(48, Math.max(3, this.s * f)); f = s / this.s;
    this.ox = x - (x - this.ox) * f; this.oy = y - (y - this.oy) * f; this.s = s; this.draw();
  }
  fit(hexes) {
    if (!hexes.length) hexes = this.map.hexes.map(h => [h.col, h.row]);
    const p = hexes.map(h => this.world(h)), xs = p.map(a => a[0]), ys = p.map(a => a[1]);
    const [x0, x1, y0, y1] = [Math.min(...xs) - 5, Math.max(...xs) + 5, Math.min(...ys) - 5, Math.max(...ys) + 5];
    this.s = Math.min(40, this.c.clientWidth / (x1 - x0), this.c.clientHeight / (y1 - y0));
    this.ox = this.c.clientWidth / 2 - (x0 + x1) / 2 * this.s; this.oy = this.c.clientHeight / 2 - (y0 + y1) / 2 * this.s; this.draw();
  }
  look(h) { if (this.s < 16) this.s = 22; const [x, y] = this.world(h); this.ox = this.c.clientWidth / 2 - x * this.s; this.oy = this.c.clientHeight / 2 - y * this.s; this.draw(); }
  pick(x, y) {
    let best = null, bd = this.s;
    for (const h of this.map?.hexes || []) { const [a, b] = this.xy([h.col, h.row]), d = Math.hypot(a - x, b - y); if (d < bd) { bd = d; best = h; } }
    this.onPick(best);
  }
  draw() {
    const {c, g} = this, dpr = devicePixelRatio || 1, W = c.clientWidth, H = c.clientHeight;
    if (c.width !== W * dpr || c.height !== H * dpr) { c.width = W * dpr; c.height = H * dpr; }
    g.setTransform(dpr, 0, 0, dpr, 0, 0); g.fillStyle = '#22424c'; g.fillRect(0, 0, W, H);
    if (!this.map) return;
    const s = this.s, seen = (x, y) => x > -s * 2 && y > -s * 2 && x < W + s * 2 && y < H + s * 2;
    const hex = (x, y, r) => { g.beginPath(); for (let i = 0; i < 6; i++) g.lineTo(x + r * Math.sin(i * Math.PI / 3), y + r * Math.cos(i * Math.PI / 3)); g.closePath(); };
    for (const h of this.map.hexes) { const [x, y] = this.xy([h.col, h.row]); if (!seen(x, y)) continue;
      g.fillStyle = GROUND[h.terrain] || GROUND.Clear; hex(x, y, s + .5); g.fill();
      if (s > 11) { g.strokeStyle = '#0000001c'; g.lineWidth = 1; g.stroke(); } }
    g.lineCap = 'round';
    for (const e of this.map.hexsides) { const a = this.xy(e.a), b = this.xy(e.b); if (!seen(...a)) continue;
      const mx = (a[0] + b[0]) / 2, my = (a[1] + b[1]) / 2;
      if (EDGE[e.kind]) { if (e.kind === 'Track' && s < 7) continue; [g.strokeStyle, g.lineWidth] = EDGE[e.kind]; g.beginPath(); g.moveTo(...a); g.lineTo(...b); g.stroke(); }
      else if (SIDE[e.kind]) { const dx = (b[1] - a[1]) / 3.46, dy = (a[0] - b[0]) / 3.46; g.strokeStyle = SIDE[e.kind]; g.lineWidth = Math.max(1, s / 7);
        g.beginPath(); g.moveTo(mx - dx, my - dy); g.lineTo(mx + dx, my + dy); g.stroke(); } }
    const font = px => `${px}px Bahnschrift, "DIN Alternate", Barlow, "Noto Sans", sans-serif`;
    if (s > 8) { g.textAlign = 'center'; g.lineWidth = 3; g.strokeStyle = '#e9d9b2cc'; g.fillStyle = '#2a2115'; g.font = font(Math.min(14, Math.max(10, s * .6)));
      const taken = [], size = Math.min(14, Math.max(10, s * .6)); // first come, first drawn: skip a name that would overprint another
      for (const h of this.map.hexes) if (h.label) { const [x, y] = this.xy([h.col, h.row]), w = g.measureText(h.label).width / 2 + 3;
        if (seen(x, y) && !taken.some(t => Math.abs(t[0] - x) < t[2] + w && Math.abs(t[1] - y) < size + 2)) { taken.push([x, y, w]); g.strokeText(h.label, x, y + s * .95); g.fillText(h.label, x, y + s * .95); } } }
    const b = this.board; if (!b) return;
    const m = Math.max(4, s * .28);
    for (const d of b.dumps) { const [x, y] = this.xy(d.at); g.fillStyle = '#1f3d2b'; g.fillRect(x - s * .75, y + s * .2, m, m); g.strokeStyle = '#fff'; g.lineWidth = 1; g.strokeRect(x - s * .75, y + s * .2, m, m); }
    for (const d of b.convoys) { const [x, y] = this.xy(d.at); g.fillStyle = '#f0c04a'; g.beginPath(); g.arc(x + s * .6, y + s * .4, m * .6, 0, 7); g.fill(); g.strokeStyle = '#14211f'; g.lineWidth = 1; g.stroke(); }
    for (const [from, to] of this.goals) { const a = this.xy(from), z = this.xy(to), t = Math.atan2(z[1] - a[1], z[0] - a[0]); g.strokeStyle = g.fillStyle = '#17466b'; g.lineWidth = 2; g.setLineDash([6, 5]);
      g.beginPath(); g.moveTo(...a); g.lineTo(...z); g.stroke(); g.setLineDash([]); g.beginPath(); g.moveTo(...z); g.lineTo(z[0] - 9 * Math.cos(t - .4), z[1] - 9 * Math.sin(t - .4)); g.lineTo(z[0] - 9 * Math.cos(t + .4), z[1] - 9 * Math.sin(t + .4)); g.fill(); }
    for (const r of this.rings) { const [x, y] = this.xy(r); g.strokeStyle = '#f0c04a'; g.lineWidth = Math.max(2, s / 8); hex(x, y, s * .94); g.stroke(); }
    const stacks = new Map(); for (const u of b.own) { const k = u.at.join(); stacks.has(k) || stacks.set(k, []); stacks.get(k).push(u); }
    for (const us of stacks.values()) this.counter(us[0].at, '#2f7fb8', us.reduce((n, u) => n + u.toe, 0), us, us.some(u => this.lit.has(u.id)), font);
    for (const e of b.enemy) this.counter(e.at, '#bf3f2f', e.units.length + '×', e.units, false, font);
  }
  counter(at, colour, label, us, lit, font) {
    const g = this.g, [x, y] = this.xy(at), w = Math.max(16, this.s * 1.3), h = w * .72;
    if (us.length > 3) { g.fillStyle = '#0005'; g.fillRect(x - w / 2 + 3, y - h / 2 + 3, w, h); }
    g.fillStyle = colour; g.fillRect(x - w / 2, y - h / 2, w, h);
    g.strokeStyle = lit ? '#f0c04a' : '#fff'; g.lineWidth = lit ? 3 : 1; g.strokeRect(x - w / 2, y - h / 2, w, h);
    if (w > 15) { g.fillStyle = '#fff'; g.textAlign = 'center'; g.font = font(Math.min(17, h * .8)); g.textBaseline = 'middle'; g.fillText(label, x, y + 1); g.textBaseline = 'alphabetic'; }
  }
}
