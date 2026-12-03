// A large long-lived tree (tens of MiB) under steady temporary churn,
// with subtrees replaced now and then (old-to-young stores). A full
// collection pays for the whole tree every time; this is the pause TD-95
// measured.
function make(d) {
  if (d === 0) { return { l: null, r: null, v: 1 }; }
  return { l: make(d - 1), r: make(d - 1), v: d };
}
function count(t) {
  var stack = [t], total = 0;
  while (stack.length) {
    var node = stack.pop();
    total = (total + node.v) | 0;
    if (node.l) { stack.push(node.l); }
    if (node.r) { stack.push(node.r); }
  }
  return total;
}
function run(n) {
  var tree = make(18);
  var x = 0, seed = 1, i, k;
  for (i = 0; i < n; i++) {
    var tmp = { a: i, b: [i, i + 1], s: "t" + (i & 15) };
    x = (x + tmp.b[1] + tmp.s.length) | 0;
    if ((i & 63) === 0) {
      seed = (seed * 1103515245 + 12345) & 0x7fffffff;
      var node = tree;
      for (k = 0; k < 12; k++) { node = ((seed >> k) & 1) ? node.l : node.r; }
      node.l = make(3);
    }
  }
  return (x + count(tree)) | 0;
}
