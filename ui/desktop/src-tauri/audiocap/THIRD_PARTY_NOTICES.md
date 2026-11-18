# Third-party notices: permagent-audiocap

## yogurt (yogurt-audio recorder)

This helper follows the approach of the `yogurt-audio` recorder in the yogurt project
(`app/native/yogurt-audio/main.swift`), and several passages are close ports of it: the
private aggregate device around a Core Audio process tap clocked by the default output and
its teardown, trusting the device's sample rate over the tap's, the microphone engine's
device selection, rate matching and restart-in-place, the microphone retry ladder, the
250 ms delivery-gap rule, and writing AAC through `AVAssetWriter` with movie fragments,
silence for missing time and a wait for the encoder. The notice below therefore applies to
this helper as a whole (every Swift source file in this directory). yogurt's private TCC
permission calls are not used.

The notice must travel with the binary too: it has to be included in the app bundle's
licences (or its licences screen), not only in this source tree.

```
MIT License

Copyright (c) 2026 Frigade

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
```
