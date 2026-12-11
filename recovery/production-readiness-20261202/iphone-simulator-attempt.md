# Disposable iPhone 17e simulator attempt

Date: 2026-12-02.

The installed iOS 27.2 runtime and `iPhone 17e` device type were used to create disposable simulator `7C9F0411-9D81-49A4-8BF8-B82B75DC1126` (“Permagent QA iPhone 17e 2026-12-02”). It booted successfully. The first-run migration took about 26 seconds.

I began a destination-specific Debug build with `xcodebuild -project ios/PermagentMobile/PermagentMobile.xcodeproj -scheme Permagent -configuration Debug -destination 'id=7C9F0411-9D81-49A4-8BF8-B82B75DC1126' -derivedDataPath /private/tmp/permagent-20261202-iphone17e-derived -jobs 1 CODE_SIGNING_ALLOWED=NO build -quiet`. Available disk fell from 4.0 GiB after simulator boot to 1.0 GiB during compilation, below the 1.5 GiB safety floor. The build was interrupted before an app was produced or installed. No screenshot or Goals UI claim is made.

The disposable device was shut down and deleted, and only the DerivedData directory created for this attempt was removed. Verification afterward showed the existing iPhone 18 Pro remained the only booted simulator. Free disk remained approximately 1.0 GiB, so this attempt stopped without retrying. A prior generic iOS Simulator build (see `agent-stress/mobile-pass.md`) compiled the iOS app, embedded Watch app, and Share extension, but is not a substitute for this device-specific launch/capture.
