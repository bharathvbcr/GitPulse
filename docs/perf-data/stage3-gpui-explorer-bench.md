# Stage 3 native GPUI explorer benchmark (`ExplorerView`)

- **GPUI version**: `0.3.0`
- **Platform**: `linux-x86_64`
- **Harness**: `headless TestAppContext + VisualTestContext + InMemoryExplorerBackend`
- **Build**: release
- **Runs**: `7`, each with a new window over 100000 files in 1100 folders
- **Command**: `cargo run --release --manifest-path crates/waylode-gpui-views/Cargo.toml -- --bench-explorer --runs 7`

> **Scope note**: the harness runs the real view, model, layout and scene, and sends input as window events. Its text system does not shape or rasterise text, nothing is drawn by a GPU, and files come from memory. These figures are not frame times on a display and do not include Git or disk time.

| Metric | min | p25 | median | p75 | IQR | p95 | max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Build the tree model (ms) | 14.501 | 15.932 | 16.454 | 16.683 | 0.751 | 18.235 | 18.818 |
| Open the window, first tree (ms) | 19.087 | 21.224 | 21.879 | 22.203 | 0.979 | 24.058 | 24.832 |
| Scroll frame, all folders open (ms) | 0.492 | 0.601 | 0.636 | 0.671 | 0.070 | 0.770 | 4.244 |
| Fold or open a folder of 1,000 files (ms) | 0.544 | 0.624 | 0.658 | 0.694 | 0.069 | 0.746 | 0.790 |
| Filter keystroke (ms) | 1.023 | 4.276 | 4.550 | 4.767 | 0.491 | 5.003 | 7.213 |
| Refresh with one new file (ms) | 23.336 | 24.966 | 25.402 | 25.954 | 0.989 | 27.762 | 28.390 |
| Keystroke in a file of 2,000 lines (ms) | 0.934 | 1.078 | 1.124 | 1.157 | 0.079 | 1.232 | 1.429 |
| Keystroke in a file of 50,000 lines (ms) | 1.120 | 1.282 | 1.351 | 1.405 | 0.123 | 1.549 | 1.713 |
| Editor scroll frame, 50,000 lines (ms) | 0.876 | 1.034 | 1.091 | 1.137 | 0.104 | 1.270 | 1.681 |
| Background work after a pause, 50,000 lines (ms) | 34.788 | 36.366 | 37.593 | 39.793 | 3.427 | 41.944 | 43.351 |
| Resident memory (MiB) | 83.199 | 86.561 | 87.371 | 88.285 | 1.725 | 88.785 | 88.785 |
| Peak resident memory (MiB) | 99.633 | 99.633 | 99.633 | 99.633 | 0.000 | 99.633 | 99.633 |

Per run there are 60 scroll frames, 20 fold toggles, 12 filter keystrokes, 40 keystrokes in each file, 60 editor scroll frames and 5 pauses. The files are Go with every tenth line changed since the last commit; the margin, the overview and the language checks are on. In the app the work after a pause, except copying the text, leaves the main thread; here it is timed in one piece, and no keystroke includes it. The spread is over all of them. Every sample is in the JSON file beside this one. The wall-clock figures share the machine with whatever else ran.
