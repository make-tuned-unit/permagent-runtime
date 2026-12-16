# Product experience review · December 15, 2026

This review covers the Command Center and the daemon interfaces it uses. The first pass focused on moments when the user needs to know what will happen next, which conversation owns an action, or what information the assistant actually has.

## What changed

| Journey | Finding | Current behavior |
| --- | --- | --- |
| Chat and voice | A release could be missed before the recording render. Old timers could interrupt a later turn or reconnect an earlier chat. | Hold and release work across a quick tap, lost focus and cancellation. Recovery belongs to the connection and turn that failed. Hands-free is available on connection. Walkthroughs honor the saved speaker choice. |
| Automations | Timezone fallback, rounding and past dates could disagree with the intended schedule. | Editable examples preserve the selected schedule. Review shows the cadence, clock and attempts. The editor checks again before posting. Duplicate names keep the draft open. The scheduler still validates custom cron expressions. |
| Computer use | A connected desktop window said little about native control. A reused card could retain an earlier approval. | The local prerequisite check reports OS support, the control switch and Accessibility separately. The guide shows extension status when known. Approval cards belong to one session and request. Long actions expand for inspection. |
| Memory and initiative | The source of a suggestion and controls for learning were hard to find. | The guide explains its next step. Memory opens saved memories, Initiative and the Decision Playbook, with separate switches and health information. The explanation shortcut prepares a question for review. |
| Meetings and app knowledge | The lesson opened Projects. Automate descriptions referred to obsolete sections. | The library, editor, activity and skill destinations are explicit. Meeting counts come from the same table as the library. Detailed meeting records stay behind the dedicated tools. |
| Finding work | Remembering a topic could still require looking in several places. | Search work groups results from available sources. Each result opens a record, conversation or preview. |
| History and drafts | A previous search could leave stale matches. Transcript previews held entire sessions. | History cancels obsolete searches and retains up to twelve previews with two short excerpts each. Drafts searches unsent text and file names in this window only. |
| Brain | Enter could activate an earlier result during a new search. A failed second page looked like the end of the list. | Old results clear immediately. Retry repeats the current query or resumes from the previous page without losing rows. |
| Voice continuity | A cached conversation could remain the voice destination after deletion. | Live deletion events and successful deletes retire the old binding. The replacement leaves another open conversation in place. |
| Profile and skills | A refresh or an older save could cover up newer edits. A skill selection could inherit another skill’s confirmation. | Profile and persona fields retain unsaved changes while mounted. Each edited skill keeps its own draft while the library stays open. Destructive confirmation resets on selection. |

## How to explore

Open **Quick actions** in the sidebar or press **⌘⇧K** on Mac or **Ctrl+Shift+K** elsewhere. Select **Guide**. Search terms such as *computer use*, *intuition*, *new automation*, *voice chat* and *past meeting* also work directly in Quick actions.

Choose **Search work** to carry a phrase from the action filter into the search form. Select one source or leave **All sources** selected. Enter submits the query. Arrow Down moves to the first result. Chat hits open their conversation. Memory hits can open a preview when the graph cannot identify the original record. Search shows up to five results per source or twenty for one source. Retry only repeats unavailable reads.

Projects, skills and schedules use local matches against fetched lists. People, meetings, chat and memory use the configured daemon’s search endpoints. Workspace search makes no request until submission. **History → Drafts** has its own local input for unsent drafts attached to existing sessions. It never passes the draft query to transcript search.

The guide checks the current conversation, model route, Home, agent roster and feature history. It prioritizes a waiting tool approval, voice trouble, incomplete chat setup, pending decisions, agent failures and stalled goals before an unused feature. Suggestions link to locally defined destinations. A failed read is labeled and can be refreshed. Closing the guide cancels pending reads. No periodic polling is added.

**Computer → Check this Mac** is a separate local request. It does not enumerate apps, open windows, request permissions, or change settings. Even a successful check cannot certify a particular chat's tool access. **Open meeting recorder** only opens setup. **New automation** only opens the editor. **Chat draft** adds text without sending it.

## Reading, navigation and responsiveness

- Chat shows who wrote each turn and reserves a filled bubble for the user. A single status line distinguishes a pending reply, live tools and approvals. The visible clock starts at three seconds and stays outside the screen reader announcement. The greeting stays silent when history or authentication fails.
- Quick Actions keeps Search work and Guide available from the keyboard without repeating both in the initial list. Home shows the Watcher update, its source and date in one row. An older observation stays labelled when refresh fails.
- Automate requests skills, proposals and enabled extensions when the Skills view first opens. Its filter clears on close or a tab change. Activity searches recent records before limiting the list to ten. A run ending no longer earns a success check by itself.
- A detached pane loads its own tool and returns its tab even if closed during loading. The floating avatar uses one voice feed and stops reading it while hidden. Chat launcher placement tracks inserted or removed footers without a full document query on each mutation.
- Both chat windows keep setup checks out of text updates. The transcript follows text that appears after the final server update, including paced text and late formatting. Scrolling up cancels a pending jump to the end.
- Detached chat reads the hands-free feed every 200 ms while visible. The mic and setup screen share the orb's feed. Changes in audio level update only the orb. Hiding the window stops these reads and leaves the main window in charge of the microphone.
- Voice distinguishes connecting, listening, waiting for a reply, speaking and disconnection. A wake phrase appears only when the engine is ready for a new turn.

### Production JavaScript

The native Vite manifest gives the following uncompressed byte counts relative to `f84da43f9`. Each row includes the entry point and all static dependencies of the named views, counting shared chunks once. These numbers exclude CSS, models, data fetches, execution and rendering. A window can load additional code based on the saved layout or the content it displays.

| Window or view | Before | After | Change |
| --- | ---: | ---: | ---: |
| Main shell | 1,230,873 | 792,741 | −35.6% |
| Home | 1,480,066 | 1,090,504 | −26.3% |
| Home with formatted chat | 1,480,066 | 1,367,277 | −7.6% |
| World | 3,324,545 | 2,954,500 | −11.1% |
| Separate chat, plain text | 771,270 | 615,030 | −20.3% |
| Separate chat, formatted | 771,270 | 777,763 | +0.8% |
| Browser pane including the browser | 869,489 | 464,910 | −46.5% |
| Terminal pane including the terminal | 869,489 | 789,354 | −9.2% |
| Floating avatar | 1,395,086 | 1,396,480 | +0.1% |

Chat previously included the formatter at startup. A formatted message or a Council report may fetch it immediately. With rich text loaded, the separate chat window uses 6,493 more bytes than the baseline. A download failure leaves readable plain text. The floating avatar still loads the 3D renderer. The improvement there is in idle work.

From `ui/command-center`, run `npm run check:startup` for browser output and `TAURI_ENV_PLATFORM=macos npm run check:startup` for native output. The checker also prints gzip sizes. It checks the detached pane before tool selection and again with each tool loaded.

### Streaming and rendering measurements

Run `./node_modules/.bin/vitest bench --run --maxWorkers=1 src/components/chat/chatTimeline.bench.ts`. On this Mac, rebuilding a timeline of 2,000 synthetic messages averaged 0.457 ms per update. Reusing completed turns when the final reply text changed averaged 0.0018 ms. Both paths receive prebuilt arrays. This isolates sorting, grouping and tool state. It excludes store dispatch, React, paint and model response time. The tests compare results after an earlier edit, reordered history, approval, tool result and the end of a turn.

Run `./node_modules/.bin/vitest bench --run --maxWorkers=1 src/components/chat/MessageList.bench.tsx` to include the store update and React commit with 1,000 mounted messages in jsdom. This excludes browser layout, paint and timed text reveals. Repeated timings varied under memory pressure. A separate test counts how often the transcript reads the store on an unrelated update. It records the same count with nine messages and with 100.

The theme test mounts 100 rows that read only colors. This previously caused 500 storage reads. The same test now records zero. Changing Reduce Motion updates the document attribute once for the entire window.

## Coverage and release checks

The interface suite also exercises Home, onboarding, projects, people, Brain, Grow, Finance, Build, terminals, browser panes, World, settings, devices, history, skills and shared controls. The changes here concentrate on the journeys above. Those other surfaces received regression coverage. Native audio quality, OS permission dialogs, remote pairing and installed-app behavior still require a device pass.

For an isolated visual pass, start `node scripts/home-review-server.mjs` from `ui/command-center`. Open the printed local URL with `?page=quick`, `?page=automate` or `?page=chat&width=390&height=640`. The fixture intercepts requests and disables real writes. Try `&state=error`, `&state=empty` and `&theme=silver`. Use `?page=quick&state=partial` and search for *garden* to check results with Memory offline.

| Check | Expected result |
| --- | --- |
| Narrow layout, large text, keyboard only | Reach every guide topic, scroll its actions, return to the prior search and close to the opener. |
| Scroll up during a streaming reply | Stay on the selected passage as the reply finishes and formatting appears. Jump to latest resumes following. |
| Hide and reopen detached chat during a call | Voice continues in the main window. The detached display immediately reflects the current session when reopened. |
| Mic denied, then available | Read the full reason, retry, enter hands-free, end the session and verify that capture stops. |
| Drop a voice connection and switch conversations | The earlier retry cannot take over the new chat. |
| Disconnect one data source | The guide identifies missing evidence while retaining available actions. |
| Review a proposed automation twice | A second navigation keeps edits. No schedule is created until the user submits. |
| Desktop control disabled or unverified | The check distinguishes unavailable data from an explicit off state. No interaction occurs in other apps. |
| Reuse a request ID in a different conversation | A previous approval is never actionable for the new request. |
| Meeting saved without a write-up | The saved count increases. The summary count changes only after a write-up exists. |
| Search while one source is unavailable | Successful groups remain usable and Retry requests only missing sources. |
| Type a new Brain query and immediately press Enter | The previous result cannot open. |
| Delete the voice conversation on another device | Voice waits for a replacement. The dock retains any separate open conversation. |
| Change a skill during editing | Returning to the first skill restores its draft. A pending deletion cannot follow selection. |
| Keep typing while saving a profile | Once the save completes the newer edit remains available to save. |
