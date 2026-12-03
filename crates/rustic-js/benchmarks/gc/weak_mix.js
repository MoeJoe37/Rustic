// Weak collections under churn: WeakMap entries whose keys mostly die,
// WeakRefs to retained targets and a FinalizationRegistry. The checksum
// only reads entries whose keys are still held, so it does not depend on
// when collections happen.
function run(n) {
  var wm = new WeakMap(), ws = new WeakSet(), held = [], refs = [], i, sum = 0;
  var registry = new FinalizationRegistry(function (h) {});
  for (i = 0; i < 512; i++) { held.push({ k: i }); }
  for (i = 0; i < n; i++) {
    var key = { k: i };
    wm.set(key, { v: i, back: key });
    ws.add(key);
    registry.register(key, i);
    if ((i & 127) === 0) {
      var keep = held[(i >> 7) & 511];
      wm.set(keep, { v: i });
      refs.push(new WeakRef(keep));
      if (refs.length > 256) { refs.shift(); }
    }
  }
  for (i = 0; i < held.length; i++) {
    var e = wm.get(held[i]);
    sum = (sum + (e ? e.v & 255 : 1)) | 0;
  }
  for (i = 0; i < refs.length; i++) { sum = (sum + refs[i].deref().k) | 0; }
  return sum;
}
