# Third-party notices: permagent-audiocap

## yogurt (yogurt-audio recorder)

Parts of this helper follow the approach of the `yogurt-audio` recorder in the yogurt
project (`app/native/yogurt-audio/main.swift`): the private aggregate device around a
Core Audio process tap clocked by the default output, trusting the device's sample rate
over the tap's, reading the tap's buffers from the end of the IOProc input list, the
microphone engine's rate matching and restart-in-place, the microphone retry ladder, the
250 ms delivery-gap rule, and writing AAC with movie fragments and silence for missing
time. The code in this directory was written for Permagent; where it follows yogurt the
source file says so at the top. yogurt's private TCC permission calls are not used.

Files: `SystemTap.swift`, `Mic.swift`, `Track.swift`.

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
