// Barrier-heavy mutation: a large old array whose elements constantly
// receive fresh objects, so most stores create old-to-young edges.
function run(n) {
  var table = [], i, sum = 0, seed = 7;
  for (i = 0; i < 100000; i++) { table.push({ id: i, link: null, box: [i] }); }
  for (i = 0; i < n; i++) {
    seed = (seed * 1103515245 + 12345) & 0x7fffffff;
    var slot = table[seed % 100000];
    slot.link = { v: i, prev: slot.link === null ? null : slot.link.v };
    if ((i & 7) === 0) { slot.box = [i, slot.box[0]]; }
    if ((i & 4095) === 0) { table[(seed >> 3) % 100000] = { id: i, link: null, box: [0] }; }
  }
  for (i = 0; i < table.length; i++) {
    var e = table[i];
    sum = (sum + e.id + (e.link ? e.link.v & 7 : 0) + e.box[0]) | 0;
  }
  return sum;
}
