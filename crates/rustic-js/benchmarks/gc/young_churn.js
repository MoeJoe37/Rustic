// Nursery churn: almost every allocation dies young, with a small window
// of survivors replaced over time. A generational collector should spend
// little time per collection here.
function run(n) {
  var keep = [], sum = 0, i;
  for (i = 0; i < 1024; i++) { keep.push({ v: i }); }
  for (i = 0; i < n; i++) {
    var o = { a: i, b: [i, i * 2], c: "s" + (i & 63), d: { e: i } };
    sum = (sum + o.b[1] + o.c.length + o.d.e) | 0;
    if ((i & 255) === 0) { keep[(i >> 8) & 1023] = o; }
  }
  for (i = 0; i < keep.length; i++) { sum = (sum + (keep[i].a | 0)) | 0; }
  return sum;
}
