# Native desktop browser bridge acceptance, December 3

The foreground Build browser in the ad-hoc sealed macOS review app opened and read two synthetic pages, then repeated both checks after an app and daemon relaunch. All four navigation requests and all four immediate reads returned HTTP 200 on their first attempt after the frontend was ready. The application and daemon SHA-256 values match the December 2 sealed bundle. [Two-run receipt](native-desktop-bridge-20261203.json) · [Bundle provenance](native-desktop-bridge-gate-20261202-v1.json)

| Run | Browser ready | First tab navigate / read | Second tab navigate / read |
|---|---:|---:|---:|
| First launch | 2,035 ms | 291 / 25 ms | 137 / 34 ms |
| Relaunch | 2,792 ms | 480 / 22 ms | 154 / 42 ms |

Each run launched the packaged daemon first. Both endpoints returned 503 while the shell was closed. The test then launched the packaged app with a fresh WebKit home, waited for its own authenticated `/events` WebSocket upgrade and Browser tab-set request, and brought the review window forward through AppKit. The HTTP client sent `POST /api/browser/navigate` and passed the acknowledged webview ID, URL and navigation generation directly to `POST /api/browser/content/read`. Each page joined two random strings in JavaScript when WebKit rendered it. The native `get_page_content` path returned the joined value, exact title and matching identity. Each fixture server saw requests for both pages. [Probe source](native-desktop-bridge.py)

To repeat on this host, use the isolated bundle and the profile root and port compiled into it. The probe checks the bundle identifier and seal, starts both processes, sets the disposable profile's wizard-complete preference if needed, and terminates its processes on exit.

```sh
python3 recovery/production-readiness-20261202/agent-stress/native-desktop-bridge.py \
  /private/tmp/permagent-native-review-20261202/final/Permagent.app \
  /private/tmp/permagent-native-review-20261202/record-qa-runtime 31873
```

Earlier launches behind another application produced repeated 504 navigation timeouts. The acceptance above covers a foreground desktop with a configured Build workspace. Background responsiveness and a fresh Developer ID-signed installation still need separate checks.
