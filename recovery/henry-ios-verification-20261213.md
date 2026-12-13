# Henry private chat and notification verification

The runtime checkpoint is `c585413ab` on `feat/henry-media-private-runtime`. Its paired discovery test used the revision 3 adapter and a loopback stub. Selecting option 2 submitted the displayed candidate ID and returned a held job. The recovered logs record 12 passing Rust tests. The earlier iOS unit run recorded 375 passes, one skip and zero failures.

## December 13 host run

The host harness compiled the Swift methods used by the composer, chat view and notification delegate. It supplied test doubles for the iOS lifecycle, notification center and pairing storage. Requests went to an authenticated loopback HTTP fixture, including the event stream used to render replies.

- Without the private-session acknowledgment, sending remained disabled and the previous draft stayed on the client. With acknowledgment, the composer started empty, posted one message to the private reply route and rendered the streamed response. The recovered fixture needed the daemon's `created` timestamp on its live message frame for the Swift decoder to render it.
- Starting from a different conversation, a simulated notification response resolved the originating session through the paired endpoint. The client deferred the switch while inactive, opened the correct transcript when active and preserved the hub's current chat. Replaying the response left one milestone.
- A delayed session creation reproduced a lost tap. The hub resolved the alert while the create was in flight, then the completion handler cleared the selection. The handler now preserves newer taps and retries the alert after creation settles. All 13 host assertions passed on three consecutive repeat runs.

The local host run saved `checked-host.log`, `checked-fixture.log` and the failing pre-fix case in `overlap-before.log`.

## December 13 simulator run

All 62 app Swift sources type-checked against the iOS Simulator SDK. The local simulator candidate contains the recompiled app code and resources from the prior Xcode build. Its ad hoc signature passed deep verification. Device Hub installed and launched it on **Permagent Henry Media Verification**. The installed debug executable matched the signed candidate by SHA-256.

The simulator displayed “Previously visible conversation.” Choosing “New private media chat” changed the composer to “Ask about your media.” Sending “Show my fixture library” displayed the streamed response “Private route confirmed.” The fixture recorded an authenticated push registration, a session creation containing only `privateMedia` and `workingDir`, and a message on the strict private route.

The app was backgrounded from the private chat with `fixture-private` current. The fixture appended “Cross-chat simulator milestone” to `fixture-thread` without broadcasting a refresh. Permagent initially used temporary banners only. After Notification Centre was enabled for Permagent on the test simulator, the operator resent the generic payload with `simctl push`.

**Cross-chat notification tap passed.** Notification Centre displayed “You have a conversation update.” Opening that alert returned to Henry and displayed “Originating conversation” followed by exactly one “Cross-chat simulator milestone.” Both messages appeared on screen and as separate text elements in the accessibility tree. The fixture recorded an authenticated alert lookup for `fixture-thread` and a history response containing two messages. After the tap, `GET /api/chat/current-session` still returned `fixture-private`.

The local run directory was `/tmp/henry-ios-recheck.MO29E823`. It held the signed `Permagent.app`, build log `simulator-candidate.log`, fixture request log `live-ui-fixture.log` and payload `conversation.apns`.
