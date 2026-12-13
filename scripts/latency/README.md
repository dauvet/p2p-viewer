# Measure display-to-display delay

This optional offline tool compares a real Windows desktop with its Mac video. It needs no clock synchronization. The viewer HUD measures a different interval, starting at the Mac compressed-frame callback.

1. Use the normal Windows desktop stream (serve), not the synthetic stream. Open [target.html](target.html) locally on Windows. Make the strip large, keep the Mac viewer visible and hide its HUD with Command-I.
2. Mount a high-speed camera so both strips are level, near the same camera scan line, straight on and in focus. Lock exposure, avoid clipping, and keep the displays still. Each strip should be at least 100 camera pixels wide, preferably several hundred.
3. Record both screens together before pressing Start. Keep the browser visible for one sequence, then stop recording. A shorter continuous clip works too. Use a constant capture rate with every captured frame preserved. Avoid interpolation, stabilization, repeated playback frames or variable-rate exports.
4. Run the analyzer from the repository root with Python 3.9+ and a desktop OpenCV installation. Substitute the actual camera capture rate, even if slow motion plays back at 30 FPS.

~~~sh
python -m pip install opencv-python
python scripts/latency/measure.py recording.mov --fps 240 --csv pairs.csv
~~~

Click the **centers** of the first black bar and last white bar on Windows, then the same on Mac. The mint ticks mark the horizontal positions. Click halfway up the strip. The printed `--points` values allow a repeat run on the same clip without the picker. CSV output is optional and never overwrites a file.

Each code appears once. The analyzer checks complementary bits, requires two consecutive readable frames and timestamps the first of those frames. It pairs only identical transitions. An unreadable state can remove two transitions. Compare matched counts against both displays and inspect the CSV for missing transitions or negative values. Poor alignment, flicker, rolling shutter, display response and discarded transitions can bias results.

Delay in milliseconds is (Mac frame index minus Windows frame index) times 1000 divided by capture FPS. The report uses nearest-rank p50 and p95. At 240 FPS one step is 4.17 ms. Results close to 12 ms need a faster camera or other independent validation. Record both refresh rates, resolution, codec and sample count. The tool does not certify the Phase 3 target or measure sustained desktop FPS.

Run `python -B scripts/latency/test_measure.py` for the synthetic checks. The video fixture simulates a three-frame offset at 240 FPS and skips one Mac state.
