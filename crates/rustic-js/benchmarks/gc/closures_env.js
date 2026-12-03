// Closures and scopes: a retained list of counters (old environments
// mutated through closures) plus short-lived closures per iteration.
function counter(start) {
  var count = start, history = null;
  return function (step) {
    count += step;
    history = { at: count, prev: history === null ? 0 : history.at };
    return count;
  };
}
function run(n) {
  var counters = [], i, sum = 0;
  for (i = 0; i < 20000; i++) { counters.push(counter(i)); }
  for (i = 0; i < n; i++) {
    var add = (function (k) { return function (x) { return x + k; }; })(i & 7);
    sum = (sum + counters[i % 20000](add(1))) | 0;
  }
  return sum;
}
