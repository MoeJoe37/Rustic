# Live search and workspace checks, 27 December 2026

This Linux sandbox run uses the original Rustic engine and the native
`view` command. It tests local fixtures. It provides no public-site
compatibility or cross-engine ranking.

## Method

The release binary at `93c901e0` used Rust 1.99.1, 16 codegen units and
LTO disabled for build time. The host reported Debian 13 x86-64 and a
Xeon Platinum 8573C. The display was Xvfb at scale 1, with a 1024 × 768
window, the sidebar enabled, system fonts and temporary profiles. Each
launch used a new local HTTP server with an explicit fixture origin.
The host denied Bubblewrap's NETLINK_ROUTE socket, so these checks used
the outer sandbox and disabled nested renderer confinement for local
fixtures only. The normal fail-closed launch was verified separately.

Each pair runs both image conditions, alternating which goes first.
The concurrent series overlapped builds, tests and packaging. The
isolated series ran without other local build or test jobs in two
batches of 20 and 14 pairs. It includes a fixture cleanup change that
stops the delayed handler on browser exit. Neither series controls CPU
frequency, host load or filesystem cache warmth.

The first action is measured from shell initialization through the
settled buffer showing the first letter. Prior screenshot encoding
contributes to this duration. Each edit sample measures input dispatch
to settled presentation before encoding the corresponding PNG. The
PNG background must reflect the page's response to the first letter,
second letter and Backspace. The fixture also checks the submitted
query, opening the article, returning to results and opening and
closing a tab. In slow trials the article request must precede the
10-second image response.

## Results

| Series | Image | Passed | Median first action | Edits | p95 edit |
| --- | --- | ---: | ---: | ---: | ---: |
| Concurrent | fast | 34/34 | 731.5 ms | 102 | 264.5 ms |
| Concurrent | slow | 34/34 | 891.7 ms | 102 | 275.6 ms |
| Isolated | fast | 34/34 | 426.8 ms | 102 | 77.7 ms |
| Isolated | slow | 34/34 | 446.3 ms | 102 | 105.1 ms |

With competing jobs the image added 160.1 ms to the median. In isolation
it added 19.5 ms, within the proposed 100 ms increase. Both isolated
first-action medians were below one second. The slow-image p95 for
edits exceeded the 100 ms target by 5.1 ms. These are fixture results
on a shared host and do not establish a general performance guarantee.

[Raw trial outcomes and numeric traces](2026-12-27-live-startup.jsonl)
include one record per launch, in execution order. Each record identifies
the series and pair. Request times in seconds start at fixture setup.
Frame times in microseconds use the local process clock. Frame numbers
restart with each renderer. No cross-process subtraction is used.

## Additional checks and gaps

- The release fixture passed with a failed image, one-second blocking
  stylesheet delay, and a busy startup script. Omitting the input handler
  failed the three visual edit checks even though navigation succeeded.
- The native desktop suite passed 21 tests and the live renderer suite
  passed six. The 30-tab workspace round trip ran in the browser model.
- The executable extracted from a locally built Debian package passed
  workspace switching, new tab and close at 640 × 420 and 1280 × 800
  logical pixels at 100%, 125% and 200%. The narrow article fixture has
  horizontal overflow. Package installation, OS registration, upgrades,
  Windows and macOS packaged behavior remain unverified here.
- The workspace-wide run stopped at a Rustic Block timing threshold under
  load. The same tests passed separately with unchanged limits. This
  result does not establish a green workspace-wide run.
- Remaining acceptance work includes normal renderer confinement on a
  supported host, comparable warm and cold reference-browser runs,
  public-site journeys, split panes, scrolling and a 30-minute soak.

To reproduce the comparison, build the binaries as described in the
[implementation ledger](../IMPLEMENTATION.md#reproducing-the-local-search-journey)
and use a new output directory on each invocation.

```sh
python3 tools/live_startup.py target/release/rustic --pairs 34 --out target/paired-search
```
