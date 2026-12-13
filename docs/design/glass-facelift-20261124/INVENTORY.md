# Permagent macOS app: Liquid Glass facelift inventory (2026-11-24)

Branch `feat/liquid-glass-facelift-20261124` @ `ae840cd07`. Read-only audit plus screenshot harness; no product code changed.
Scope: `ui/command-center/src` (715 tsx files, 32 component dirs, 449-line `App.tsx`). Sections: 1 surfaces, 2 primitives, 3 hardcoded backgrounds, 4 glass machinery, 5 diagnosis, 6 themes, 7 chrome modules, 8 harness.

## 1. Surfaces

There is **no URL router**. Navigation is store-driven (`lib/store.ts`: `activePanel`, `activeWorkspaceId`, workspace `layoutJson`). The only URL switch is `?view=` in `main.tsx`. `#claim=` / `#token=` fragments are pairing, not navigation. "Reach" below is therefore a click path.

### 1.1 Entry roots (what the Tauri windows and the browser load)
| Root | File | Reach |
|---|---|---|
| Main app | `src/App.tsx` | `/ui/` (default) |
| Chat window | `src/ChatApp.tsx` | `/ui/?view=chat` (Tauri `chat` window, also `createChatWindow`) |
| Detached pane window | `src/PaneWindowApp.tsx` | `/ui/?view=pane` (terminal/browser pane popped out) |
| Dev harnesses | `CyborgTest.tsx`, `StargateTest.tsx` | `?view=cyborg-test|stargate-test`, `import.meta.env.DEV` only |
| Other html entries | `forum.html`, `worldcensus.html`, `world-voice-check.html` | standalone World pages (dev/evidence) |

### 1.2 App phases (`App.tsx`)
| Phase | File | Reach |
|---|---|---|
| Boot / connect / unpaired | `components/splash/BootScreen.tsx`, `Splash.tsx` | first paint; unpaired browser shows an opaque fixed gradient (`BootScreen.tsx:182`) |
| Setup wizard (6 steps) | `components/wizard/WizardShell.tsx`, `StepWelcome/Agent/Model/Folders/Extras/Review.tsx`, `StepFrame.tsx` | `/config/startup` without `wizard_complete` |
| "Unavailable" error | inline in `App.tsx` | malformed startup config |
| Main shell | `App.tsx` -> `Sidebar` + titlebar band + `<main>` + `ChatLauncher` + `ChatDock` | phase `app` |

### 1.3 Workspaces (sidebar rows; `TOOL_COMPONENTS` in `workspaces/WorkspaceRenderer.tsx`, all stay mounted, inactive ones `display:none`)
| Tool | Component | Reach | Shared containers used |
|---|---|---|---|
| dashboard (Home) | `dashboard/Dashboard.tsx` + 15 cards in `dashboard/cards/` | Sidebar Home | ViewHeader, Card, DetailModal, ConfirmDialog |
| projects | `projects/ProjectsView.tsx` (+ `ProjectWorkspace` tabs Overview/Details/Kanban, `ProjectOverview`, `ActivityPanel`, `DocumentsPanel`, `NotesPanel`, `PeoplePanel`, `GuardPanel`, `MarketPanel`, `EcosystemPanel`, `CodeIndexPanel`) | Sidebar Projects, open a project | ViewHeader, Card, Glass, Popover, Surface, ListRow |
| people | `people/PeopleView.tsx`, `PeopleDirectory`, `PeopleGraphCanvas`, `MergePersonPanel` | Sidebar People | ViewHeader |
| build | `build/BuildView.tsx` | Sidebar Build | (own layout) |
| grow | `grow/GrowView.tsx` tabs Actions/Results/Strategy/Calendar/Analytics (23 files) | Sidebar Grow | ViewHeader, ConfirmDialog, DetailModal |
| finance | `finance/FinanceView.tsx` tabs Household/Holdings/Research | Sidebar Finance | (own layout) |
| automate | `automate/AutomateView.tsx` tabs Automations/Activity/Skills | Sidebar Automate | ViewHeader, Glass, FormModal, ConfirmDialog |
| world | `world/forum/ForumAppView.tsx` (125 files, Three.js) or legacy `world/WorldView.tsx` | Sidebar World | Glass (HUD) |
| memory | `brain/BrainView.tsx`, `BrainList.tsx` | Sidebar Brain | Glass, ListRow, ConfirmDialog |
| chat | `chat/ChatView.tsx` (layout tool, also the dock body) | workspace with a chat panel | ViewHeader |
| trace / skills / terminal / browser | `trace/ExecutionTrace.tsx`, `skills/SkillsPanel.tsx`, `terminal/TerminalManager.tsx`, `browser/` | layout tools; terminal and browser are native Tauri webviews | see section 7 |

### 1.4 Overlay panels (`activePanel`, absolutely positioned over the workspaces)
| Panel | File | Reach |
|---|---|---|
| Settings (13 sections) | `settings/SettingsView.tsx` (25 files) | Sidebar Settings or Cmd+, ; sections Preferences, Persona, Agents, Memory, Autonomy & guardrails, Tools, Models, API keys, Devices, Services, Appearance, Shortcuts, Privacy & data |
| History (4 segments) | `history/HistoryView.tsx`, `sessions/SessionsList.tsx`, `inbox/`, Activity, Spend | Sidebar History |
| Meetings library + meeting page | `meetings/MeetingsView.tsx`, `MeetingsLibrary.tsx`, `MeetingPage.tsx`, `TranscriptColumn`, `SummaryEditor`, `SideColumn` | Sidebar Meetings, open a row |
| Skills library | `skills/SkillsPanel.tsx` | `activePanel='skills'` (agent navigate, accept a skill proposal) |

### 1.5 Modals, sheets, drawers and popovers
Shared shells: `common/DetailModal.tsx` (14 users), `common/FormModal.tsx`, `common/ConfirmDialog.tsx` (23 files), `common/Popover.tsx` (14 users), `common/Tooltip.tsx`.
| Surface | File | Reach | Shell |
|---|---|---|---|
| Goal detail | `goals/GoalDetailModal.tsx` (host in App.tsx) | open a goal card anywhere (Home Active goals, World plaques) | DetailModal |
| Person detail | `projects/PersonDetailModal.tsx` (host in App.tsx) | People, click a person; project People panel | DetailModal |
| Card detail | `projects/CardDetailModal.tsx` | Project Kanban, click a card | DetailModal, Card |
| Document viewer | `projects/DocumentViewer.tsx` | Project Documents | DetailModal |
| Guard panel dialog | `projects/GuardPanel.tsx` | Project guard | DetailModal |
| Add-card picker | `dashboard/AddCardPicker.tsx` | Home, Customize | DetailModal, ListRow |
| Layouts gallery / preview | `dashboard/LayoutsGallery.tsx`, `LayoutPreviewOverlay.tsx` | Home, Layouts | DetailModal |
| Home overflow menu | `dashboard/DashboardOverflowMenu.tsx` | Home header three-dot | own menu |
| Reset dashboard confirm | `Dashboard.tsx:750` | overflow menu, Reset | ConfirmDialog |
| Decision inbox / review | `dashboard/decisions/DecisionInbox.tsx`, `DecisionReview.tsx`, `DecisionItem.tsx`, `OwnerReviewPanel.tsx`, `DiscussionPane.tsx` | Home Decisions card, Open inbox | DetailModal, Card, ConfirmDialog |
| Calendar event popover | `dashboard/cards/calendar/EventPopover.tsx` | Home Calendar, click an event | Popover |
| Provider modals | `settings/ConfigureProviderModal.tsx`, `AddCustomProviderModal.tsx`, `ProviderModelPicker.tsx` | Settings, Models | DetailModal, Glass |
| Settings confirms | `BackupsSection`, `GmailConnectSection`, `LocalModelsSection`, `MessagingGatewaysSection` | Settings sections | ConfirmDialog, ListRow |
| Post media viewer | `grow/PostMedia.tsx` | Grow Actions, click media | DetailModal |
| Session picker | `chat/SessionPicker.tsx` | Chat header | Popover, ListRow |
| Model picker | `chat/ModelPicker.tsx` | Chat composer | own |
| Chat dock (right drawer) | `chat/ChatDock.tsx` | click "Chat with <agent>" | ViewHeader (own panel) |
| Chat launcher (FAB) | `chat/ChatLauncher.tsx` | bottom right on all views | Glass |
| Notification tray + toasts | `notifications/NotificationHost.tsx`, `Toast.tsx` | Sidebar Notifications; toasts on events | Glass, ListRow |
| Meeting popovers | `voice/MeetingStartPopover.tsx`, `meetings/WriteAgainPopover.tsx`, `meetings/people.tsx` | Sidebar Meetings recorder; meeting page | Popover |
| Voice | `voice/VoiceHost.tsx`, `VoiceConfirmCard.tsx`, `VoicePicker.tsx`, `MeetingRecorder.tsx`, `PanelFrame.tsx`, `CallOfferSurfaces.tsx` (rail call offer) | voice session; call detection | Glass (PanelFrame) |
| Workspace save error chip | `workspaces/WorkspaceSaveErrorChip.tsx` | on layout save failure | own |
| Version skew banner | `version/VersionSkewBanner.tsx` | app/daemon version mismatch | own |
| Inspection panel | `inspection/InspectionPanel.tsx` | Browser pane inspect | Glass |
| Person search / merge | `people/PersonSearchPicker.tsx`, `MergePersonPanel.tsx` | People, merge; Meeting attendees | own |
| World panels | `world/forum/places/PlacePanel.tsx`, `WorldAppearance.tsx`, `PickerHUD.tsx`, `AgentPicker.tsx` | World, click a place or Appearance | Glass (ForumView) |
| Sidebar tooltip | `sidebar/SidebarTooltip.tsx` | hover a collapsed rail row | own |

### 1.6 Counts
- Entry roots 3 (+2 dev); app phases 4; sidebar workspaces 9 default (Home, Projects, People, Build, Grow, Finance, Automate, World, Brain) over 14 tool types; overlay panels 4 (Settings 13 sections, History 4 segments, Meetings 2 views, Skills 1); tabbed sub-views about 20 (Project 3, Grow 5, Finance 3, Automate 3, wizard 6).
- Modal/sheet/drawer/popover surfaces: about 40 distinct (14 DetailModal users, 1 FormModal, 23 files with ConfirmDialog, 9 Popover users, 4 pickers, 3 drawers: chat dock, notification tray, decision review).
- The harness captures **52 surfaces** x 3 themes (156 shots; 3 sensitive panes skipped by default) (see section 8); the rest are listed there as not captured, with reasons.

## 2. Shared primitives: what is actually reused

Counts are non-test `.ts/.tsx` files under `ui/command-center/src` that import the primitive (grep of the import path; the defining file excluded). Paths are in `src/components/common/` unless noted.

| Primitive | File | Importing files | What it paints |
|---|---|---|---|
| Button | `Button.tsx` | 195 | `--pa-btn-*` CSS vars (index.css ~437-479), fill tokens; transparent rest state |
| Tooltip | `Tooltip.tsx` | 101 | floating popover material (glass tier); fixed-position |
| Field | `Field.tsx` | 62 | `--pa-field-bg` (index.css:600), `colors.inputBg` |
| IconButton | `IconButton.tsx` | 34 | same `--pa-btn-*` ladder |
| Chip | `Chip.tsx` | 33 | tinted `alpha()` fills |
| Glass / useGlass / glassSurface | `Glass.tsx` | 32 (28 use useGlass/glassSurface) | THE glass material: `THEME_GLASS` tier bg + `backdropFilter` + rim shadow |
| StateBlock | `StateBlock.tsx` | 19 | no fill (empty/error text) |
| Card | `Card.tsx` | 18 | `colors.surface` + border + faint shadow |
| Expand | `Expand.tsx` | 17 | none (disclosure) |
| Popover | `Popover.tsx` | 14 | panel glass tier via `glassSurface()` (fixed position, own backdrop-less) |
| DetailModal | `DetailModal.tsx` | 14 | opaque modal body (`colors.surfaceHi`) over theme `veil`; `placement="contained"` drawer variant |
| Toggle | `Toggle.tsx` | 13 | accent / fill tokens |
| ListRow | `ListRow.tsx` | 13 | transparent, hover `fillHover`, selected `selectionInactive`/cyan |
| AsOf | `AsOf.tsx` | 11 | text only |
| ViewHeader | `ViewHeader.tsx` | 10 | `useGlass('bar')` background (line 99) unless `surface` prop forces an opaque cut (`hardScrollEdgeSurface`, line 45) |
| ConfirmDialog | `ConfirmDialog.tsx` | 10 | wraps modal shell; opaque |
| Skeleton | `Skeleton.tsx` | 7 | fill tokens |
| Presence | `Presence.tsx` | 6 | mount/exit animation only |
| ShakeAlert | `ShakeAlert.tsx` | 4 | none |
| ErrorBoundary | `ErrorBoundary.tsx` | 3 | fallback with literal colours (see section 3) |
| H1, SegmentedControl, JobProgress, AnimatedNumber | | 3 / 2 / 2 / 2 | |
| FormModal | `FormModal.tsx` | 1 | opaque modal shell |
| Surface | `Surface.tsx` | 0 by relative-import regex, but widely used by name in Sidebar/ChatDock/ProjectsView/Terminal (those matches are the word, not the component). Treat as under-adopted. | levels card / inset / well, all opaque by design (header comment: "content never wears glass") |
| Toast / NotificationHost | `components/notifications/` | via `lib/notifications` 13 files | glass reference conversion (Glass.test.tsx:161) |

Non-primitive tokens consumed everywhere (the real "restyle first" lever): `colors.surface` 132 lines / 78 files, `colors.surfaceHi` 85 / 53, `colors.bgDeeper` 46 / 27, `colors.bg` 34 / 25, `gradient.workspace` 20 / 13, `gradient.shell` 10 / 4. `useGlass`/`glassSurface` 28 files.

Hand-rolled instead of a primitive:
- Raw `<button>`: 88 occurrences in 52 files (`rawButton.test.ts` freezes the set; `Button`/`IconButton` are the migration targets).
- Ad-hoc fixed-position overlays/sheets (`position:'fixed'` or `fixed inset-0`): 22 files: ChatApp, ProviderModelPicker, BootScreen, Splash, ProjectsView, ChatDock, ChatLauncher, PersonDetailModal, Lightbox, WizardShell, InspectionPanel, Dashboard, Tooltip, WorkspaceSaveErrorChip, VoiceConfirmCard, Popover, DetailModal, PanelFrame, BrainView, NotificationHost (the last four+ are the primitives themselves). Genuinely hand-rolled: Lightbox, InspectionPanel, WizardShell, BootScreen, Splash, ChatLauncher, VoiceConfirmCard, ProjectsView, Dashboard, BrainView.
- `role="dialog"`/`aria-modal`/`createPortal` users: Popover, Tooltip, DetailModal, FormModal, SidebarTooltip, ProviderModelPicker, ChatDock, MeetingRecorder, AddCardPicker, DecisionInbox/Review/Item, homeFocus, AutomateView, world/forum (ForumView, PlacePanel, WorldAppearance).

Restyle order: (1) tokens (`THEME_GLASS`, `RAIL_FILL_OVER_VIBRANCY`, `gradient.*`), (2) `Glass.tsx`/`Surface.tsx`/`Card.tsx` (one edit reaches 32+18 files), (3) `ViewHeader`, `Popover`, `Tooltip`, `DetailModal`/`FormModal`/`ConfirmDialog`, (4) `Button`/`IconButton`/`Field`/`Chip`/`ListRow` via CSS vars in index.css (zero-JS retune), (5) view-root wrappers (section 5).

## 3. Hardcoded backgrounds bypassing tokens

Method (re-runnable: `node scratchpad/glass-audit-91d4/bgcount.mjs <abs path to ui/command-center/src>`; the script is reproduced into `scripts/glass-shots/` if the parent chooses). Scope: non-test `.ts/.tsx/.css` under `src`. Regexes, with COL = `#hex{3,8}|rgb[a](...)|hsl[a](...)`:
- (a) `\b(background|backgroundColor|background-color)\s*:\s*['"\`]?\s*COL` (inline styles / style objects; in `.css` files reported as (d))
- (b) `\bbg-\[(#|rgb|hsl)[^\]]*\]`
- (c) `bg-(slate|gray|zinc|neutral|stone|<tailwind colour>)-NNN`, `bg-black`, `bg-white` (with optional `/alpha`); (c2) `bg-dark-*`
- (e) `(linear|radial|conic)-gradient(...COL`

Result: **45 sites total**: (a) 15, (b) 0, (c) 9, (c2) 0, (d) CSS literals 4, (e) literal gradients 17 (9 of them inside `styles/tokens.ts`, the token source itself, i.e. legitimate). Excluding tokens.ts: 36. A looser one-line grep (any line with `background...:` containing a hex or rgba) gives 28 outside tokens.ts.

`bg-dark-*` Tailwind classes: 0 uses (they map to `--tw-dark-*` vars set by `_syncCssVars`, tailwind.config.js:30-38, so they would be tokenised anyway). Only `index.css:45` (`body { background: rgb(var(--tw-dark-bg, 11 18 32)) }`) consumes them.

| Directory | Sites |
|---|---|
| components/world | 10 (9 inline: WorldDataFixturePanel 2, WatcherBeacon, PetitionBasin, Horologium, GoalPlaques, HenryToolSigil, ForumPlaque; forum.css 1; ForumLighting 2 are 3D scene colours) |
| styles/tokens.ts | 9 (gradients, intentional) |
| components/skills | 8 (all `bg-emerald-400`/`bg-slate-500`/`bg-slate-400/10` status dots: SkillCard 5, SkillDetailPanel 3) |
| components/settings | 5 (SettingsView 5; e.g. line 2021 `background:'#fff'` for a QR image tile) |
| index.css | 4 (scrollbar fallbacks, `::selection` rgba 0.28 cyan x2, 1 gradient) |
| components/common | 2 (ErrorBoundary) |
| CyborgTest.tsx, StargateTest.tsx (DEV-only harness views) | 1 each |
| components/dashboard, mobius, people (PeopleGraphCanvas), sessions (SessionsList `hover:bg-white/[0.03]`), hooks/useAppNavigate.ts | 1 each |

Top files: tokens.ts 9, SettingsView.tsx 5, SkillCard.tsx 5, index.css 4, SkillDetailPanel 3, ErrorBoundary 2, WorldDataFixturePanel 2, then 1 each.

Conclusion: literal bypasses are tiny (about 1 per 20 files) and almost none are on the opaque-window path. The flatness is caused by TOKEN-driven opaque paints (section 5), not hex literals. Per-directory `tokenFitness.test.ts` gates (projects, automate, inbox, terminal, grow, dashboard/decisions, notifications/tokens.fitness, world/hudChromeTokens, browser/terminal chrome tests) already forbid literal colours in those dirs, and `styles/shell.test.ts:119` forbids any hex/rgb/hsl in shell files.

Reconciliation with `styles/bypassBudget.test.ts`: it does NOT count backgrounds. Its channels are Tailwind arbitrary `text-[..px]`, arbitrary `rounded-[..]`, `backdrop-blur*`, `z-*`, CSS-file radius/font/backdrop/z-index literals, inline `zIndex`, hex-alpha concatenation (`${c}22`), inline `outline:none`, `focus:outline-none`. Each budget equals the current count (a lowering commit must edit the number; adding fails). So a facelift that adds `bg-[..]` or literal backgrounds is NOT caught by it; one that adds `backdrop-blur` classes or CSS `backdrop-filter` or `z-*` IS.

## 4. Current glass machinery

### Native side
- `ui/desktop/src-tauri/tauri.conf.json:32-36`: main window `"transparent": true`, `"windowEffects": {"effects":["sidebar"], "state":"followsWindowActiveState"}`, `titleBarStyle: "Overlay"`, `decorations: true` (lines 23-26), `trafficLightPosition {x:12,y:22}`. This makes tauri/window-vibrancy insert one NSVisualEffectView ("NSVisualEffectViewTagged") covering the window, UNDER the WKWebView, using the `sidebar` material.
- `src-tauri/src/chrome.rs:266` `make_window_transparent` (macOS): `ns_window.setOpaque(false)` + `setBackgroundColor(NSColor::clearColor())` (275-276), then KVC `drawsBackground = false` on the WKWebView via `with_webview` (281-296; needed because the signed bundle and the `unstable` `add_child` path drop what `transparent:true` should do, tauri#13415), then logs `[chrome] main window: opaque=.. material_views=N` counting subviews whose class name contains "VisualEffect" (301-322). No-op off macOS (326). Invoked at startup from `main.rs:467` and for frontend-created windows via the `make_window_transparent_cmd` command (chrome.rs:334, registered main.rs:446). `reinset_traffic_lights` (chrome.rs:342, main.rs:445) and `ensure_inset` (151, main.rs:346/491) place the traffic lights; `chrome.rs:427-444` test asserts config still says transparent:true.
- Only `chrome.rs` and `main.rs` touch vibrancy/transparency. Detached pane windows stay opaque; chat window is created transparent (`lib/chatWindow.ts`, then `applyWindowTransparency`).

### Web side
- `NATIVE_WINDOW_IS_OPAQUE = false` (`lib/windowChrome.ts:~36`) and `NATIVE_VIBRANCY_CLASS = 'native-vibrancy'`. `clearPageBackgroundForVibrancy()` (windowChrome.ts, ~lines 96-106) adds the class to `<html>` AND sets `html.style.background='transparent'` (beats index.html's inline anti-flash paint). It returns immediately unless `!NATIVE_WINDOW_IS_OPAQUE && '__TAURI_INTERNALS__' in window`. Callers: `App.tsx` (effect, `useEffect(() => clearPageBackgroundForVibrancy(), [])`) and `ChatApp.tsx:81`.
- Therefore the class is set ONLY inside Tauri. The identical bundle is served by the daemon at `/ui/` (vite `base: '/ui/'` when not Tauri, `vite.config.ts`; `PERMAGENT_UI_DIR` / `ui/command-center/dist`, `routes/mod.rs:313`) to phones and remote browsers, including the pairing path (`#claim=` / `#token=` handled in `lib/api.ts`; the BootScreen `unpaired` state, `components/splash/BootScreen.tsx:26,140-156`, paints its own `position:fixed` radial gradient on `colors.bg`, line 182-183). In a browser `html` keeps the anti-flash colour (`index.html:6`: `#F8FAFC` silver / `#0B1220` dark) and `index.css:45` body bg, so remote surfaces stay fully opaque. Any facelift that makes shell paints translucent MUST be gated on the same Tauri/`native-vibrancy` condition or phones show the bare page colour through transparent layers.
- `index.css:51-55`: `html.native-vibrancy, body, #root { background: transparent }`. Other HTML entries: `forum.html`, `worldcensus.html`, `world-voice-check.html` (standalone World pages, not the shell).
- `App.tsx:374` shell div `background: NATIVE_WINDOW_IS_OPAQUE ? gradient.shell : 'transparent'`; `App.tsx:399` content column gets `gradient.shell` when transparent; `App.tsx:222` `setBackgroundColor(gradient.shell)` skipped while transparent.

### Tokens (`src/styles/tokens.ts`)
- `GlassSurface` 919, `ThemeGlass` 956, `GLASS_TIERS` 971: control {light .64 / dark .76, blur 12, sat 180}, bar {.80/.84, 20, 160}, panel {.82/.86, 24, 150}, glassHi {.92/.94, 24, 150}.
- `_rim` ~1190, `_ambient` ~1200, `_glass(surface, light, ic)` 1231 (fill = theme `surface` at tier alpha; `opaque` = flat surface for Reduce Transparency), `THEME_GLASS` 1256 (aurora shares dark's), `THEME_GLASS_IC` 1263 (Increase Contrast: alpha .92-.97 + 1px rim), `getThemedGlass` ~1270, `glassSeamShadow` 1295, `RAIL_FILL_OVER_VIBRANCY` 1327 (dark/aurora surface @0.5, silver @0.62), `THEME_GRADIENTS` 1339 (workspace / card / shell / sidebar / navRail / dropdown / dropdownSolid), `getReduceTransparency` 1732, `getIncreaseContrast` 1769.
- `_syncCssVars` also exports `--pa-glass-{control,bar,panel}-{bg,filter,shadow}` (collapsed to flat/none under Reduce Transparency) for stylesheets.
- `components/common/Glass.tsx`: `glassSurface(surface, reduceTransparency)` 62 (adds `-webkit-` twin; drops the filter entirely under Reduce Transparency), `useGlass(variant)` 79, `ShapeInsetContext` 91, `useConcentricRadius` 98, `<Glass>` 125. `Surface.tsx` is the opaque counterpart. `styles/reduceTransparency.ts`: Rust pushes NSWorkspace Reduce Transparency; `initReduceTransparencyBridge()` called from App and `useGlass`; in a browser the bridge no-ops (glass stays on).
- `Sidebar.tsx:253-260,330`: rail fill = `RAIL_FILL_OVER_VIBRANCY[theme]` when transparent and not Reduce Transparency, else `glassHi`; `boxShadow: glassSeamShadow(theme,'glassHi','right')`; no CSS blur ("the blur is the window's").

### Tests and what they freeze
- `styles/glassTokens.test.ts`: dark glass verbatim; larger surface = more opaque; tier order by text load; translucent fill always paired with a filter and blur always paired with saturate; blur <= performance ceiling (24px); Reduce Transparency collapses to `opaque`; glass derived from each theme's own surface; silver rim polarity inverted. Also fill-token and space-scale cases. A facelift that retunes tier alphas/blur must update the ordering/ceiling assertions and the "dark verbatim" snapshot.
- `styles/backdropFilter.test.ts`: only `styles/tokens.ts` and `components/common/Glass.tsx` may write `backdropFilter`/`backdrop-filter` (regex at line ~24); a `LANE_OWNED` register (line ~44) freezes remaining hand-rolled counts in world/** etc.; entries can only shrink. New glass must go through `<Glass>`/`glassSurface()`.
- `styles/bypassBudget.test.ts`: see section 3 (backdrop-blur Tailwind classes, CSS backdrop-filter, z-index budgets).
- `components/sidebar/sidebarGlass.test.tsx`: rail wears glassHi fill + rim per theme; never asks for CSS blur; flat under Reduce Transparency; rail/header seam hairlines (right on rail, bottom on header; kept under Reduce Transparency).
- `components/sidebar/sidebarVibrancy.test.tsx`: over transparent window rail uses `RAIL_FILL_OVER_VIBRANCY`; keeps glassHi while opaque; flat under Reduce Transparency regardless.
- `components/projects/ProjectKanban.glass.test.tsx`: "content layer stays opaque (D1)": column has solid theme fill and no backdrop filter; card opaque; glass only on the card menu; concentric radii; pointer ladder; <500ms transitions.
- `components/common/Glass.test.tsx`: glassSurface fill+filter+webkit twin, drops filter under RT; `<Glass>` applies to itself not children; follows theme; concentric context; notification tray/toast on real glass (line 161). `Card/Surface/Popover/Tooltip/ViewHeader.test.tsx` also assert material.
- `styles/shell.test.ts:119`: shell files carry no hex/rgb/hsl; geometry agrees with tauri.conf.json and Rust constants (lines 78-117); `chrome.rs:427` mirrors it in Rust.
- Per-surface gates with glass/backdrop language: `terminalChrome.test.ts`, `browserChrome.test.ts`, `world/hudChromeTokens.test.ts`, `world/forum/ForumSurfaceMaterials.test.ts`, `passportHeader.test.tsx`, `NotificationHost.test.tsx`, `BuildView.rail.test.tsx`, `ModelPicker.test.tsx`, `PersonDetailModal.consolidation.test.tsx`, `semanticContrast.test.ts` (text contrast on glass/IC), `accessibilityPrefs.test.ts`, plus `tokenFitness.test.ts` in projects, automate, inbox, terminal, grow, dashboard/decisions.

## 5. Diagnosis: why the real window looks flat and opaque

The native stack is correct (transparent NSWindow + sidebar NSVisualEffectView + `drawsBackground=false`; chrome.rs:275-296). Material is visible only where the web layer paints nothing. Paint order, window to content:
1. `index.html:6` inline `html.style.background` (#F8FAFC/#0B1220): cleared to `transparent` by `clearPageBackgroundForVibrancy` and `index.css:51-55`; `index.css:45` body bg also overridden. OK once the class is set (Tauri only).
2. `App.tsx:374` shell div: transparent. OK.
3. `Sidebar.tsx:258-260/330` rail fill: 50% dark / 62% silver of `surface` over material. Only the rail is see-through; intended, and the only glass visible today. Rail is ~240px or collapsed rail wide: a small fraction of the window.
4. **`App.tsx:399` content column `background: gradient.shell`** (`#0B1220` dark, `#0e0a1e` aurora, `#FFFFFF` silver; tokens.ts:1339-1371). Opaque, covers everything right of the rail, full height including the titlebar band (`App.tsx:403` drag region sits inside it). By design per the windowChrome.ts comment ("content column stays opaque"), but it is the single largest opaque layer (~80-95% of window area).
5. `main`/`DropZone`/`MainContent` (`App.tsx` ~407-412): no paint of their own.
6. Workspace roots each paint another opaque layer on top: `gradient.workspace` in Dashboard.tsx:378, ProjectsView.tsx:196/206/319/902/920/934/945, ProjectDetails.tsx:69, ProjectOverview.tsx:78, ProjectWorkspace.tsx:73, GrowView.tsx:319, PeopleView.tsx:131, PeopleGraphCanvas.tsx:154, BrainView.tsx:466, FinanceView.tsx:565, BuildView.tsx:166, AutomateView.tsx:782 (20 lines / 13 files); `gradient.shell` in SettingsView.tsx:2510 (+ rail `gradient.navRail` 2511), InboxPanel.tsx:264; `colors.bg` in ChatView.tsx:101, SkillsPanel.tsx:63, Browser.tsx:1470/1659, TerminalManager.tsx:578/588/724, Dashboard.tsx:310; `colors.surface` in HistoryView.tsx:111/153 (History root is a flat surface), ChatDock.tsx:311 (explicit D1 opaque dock). MeetingsView paints through its subcomponents' `surface/surfaceHi`.
7. `ViewHeader.tsx:99` `useGlass('bar')` fill (84% dark / 80% silver) but on top of the opaque workspace gradient, so it blurs nothing (the file's own comment, lines 85-91, says so); with `surface` prop it is forced fully opaque (45-46).
8. Cards/Surfaces: `Card`/`Surface` = `colors.surface` (opaque by design, spec section 1.2). Modals: `DetailModal`/`FormModal` bodies opaque `surfaceHi`.
9. Terminal xterm background `xtermTheme.ts:91` (`bgDeeper`, aurora `shell`), Terminal.tsx:781.

Top 3 offenders by area x impact:
1. `App.tsx:399` content column `gradient.shell` (whole window right of the rail; blocks the material everywhere).
2. The `gradient.workspace` / `colors.bg` view-root wrappers (Dashboard.tsx:378, ProjectsView.tsx:319, PeopleView.tsx:131, GrowView.tsx:319, SettingsView.tsx:2510, BuildView.tsx:166, FinanceView.tsx:565, AutomateView.tsx:782, ChatView.tsx:101, HistoryView.tsx:111): a second opaque fill per view, so even removing #1 changes nothing until these go.
3. `ChatDock.tsx:311` opaque `colors.surface` dock + `ViewHeader.tsx:99`/`:46` header (bar glass blurs an opaque fill; forced opaque when `surface` is set): the only floating-chrome candidates that currently demonstrate no glass at all. (Runner-up: the `glass` tier alphas 0.80-0.94 in `GLASS_TIERS` 971-976 and `RAIL_FILL_OVER_VIBRANCY` 1327 are themselves high; tiers are 76-94% opaque so even correctly placed glass reads nearly flat.)

Expected-by-design opaque: cards, lists, transcripts, modal bodies, kanban columns (backdropFilter/Kanban/Glass tests assert it). Offenders for a facelift: #1, #2, and the glass tiers' alphas, since the spec reserves glass for the control/navigation layer (rail, header, toolbars, popovers) which must sit over something visible. Browser/phone safety: whatever replaces #1/#2 must stay opaque when `html.native-vibrancy` is absent.

## 6. Theme system

- Ids: `ThemeId = 'dark' | 'aurora' | 'silver'` (tokens.ts:776); preference `ThemePref = ThemeId | 'system'` (1447); `THEME_PREFS` 1449. There is NO separate `light` theme: "light" in the UI sense is `silver` (also `color-scheme: light` only for silver, tokens.ts:1612). Legacy `'slate'` migrates to `'silver'` (1453, 1470). Aurora is a second dark variant (purple shell `#0e0a1e`).
- Storage/switch: localStorage key `permagent-theme` (tokens.ts:1468 read, `setTheme(pref)` 1478 writes + resolves + notifies listeners). `'system'` resolves via `prefers-color-scheme` (`_resolve` 1463: dark if OS dark, else silver) with a live listener (1484-1491). Cross-window sync via `window 'storage'` event (1639-1645). `useTheme()` (`styles/useTheme.ts`) subscribes via `onThemeChange`. In Tauri `App.tsx` also calls `win.setTheme('light'|'dark'|null)` (App.tsx ~216) so NSApp appearance (and thus the sidebar material) follows.
- Anti-flash: `index.html:5-16` reads `permagent-theme` before any module runs, sets `colorScheme`, `html.style.background` (`#F8FAFC` silver, else `#0B1220`) and `html.dark` class (not for silver). Tailwind `darkMode: 'selector'` (tailwind.config.js).
- CSS variables (written to `<html>` by `_syncCssVars`, tokens.ts:1572-1628, on every theme change): `--tw-dark-bg|surface|surface-2|text|muted` (RGB triplets), `--tw-accent`, `--tw-accent-dim`, `--tw-input-bg`, `--tw-danger|success|warning`, `--tw-status-ok|warn|error|info`, `--tw-dark-border`, `--tw-accent-glow`, `--pa-focus-ring|halo`, `--pa-selection-inactive(-fg|-muted)`, `--pa-accent-text`, `--scrollbar-thumb(-hover)`, `color-scheme`, `--pa-*` scale vars from `cssScaleVars()` (radius/type/font/motion), `--pa-glass-{control,bar,panel}-{bg,filter,shadow}`, plus `data-reduce-transparency`, `data-increase-contrast` (tokens) and `data-reduce-motion` (useTheme) attributes on `<html>`; `data-inactive` via `styles/windowFocus.ts`. Component CSS vars `--pa-btn-*`, `--pa-field-bg`, `--pa-menu-hl` live in `index.css` (437-479, 600, 802). Tailwind maps `dark.*`, `accent.*`, `status.*` to these (tailwind.config.js:30-52).
- Palettes: `DARK_COLORS` (~976), `AURORA_COLORS`, `SILVER_COLORS` (`THEME_COLORS` 1372, `THEME_COLORS_IC` 1399), gradients `THEME_GRADIENTS` 1339. `docs/design/silver-theme-system.md` documents the brand palette (Pearl White `#F8FAFC`, Liquid Silver `#D8DEE8`, Titanium `#A7B0BE`, Graphite `#1E2530`, Chrome Mist `#EEF2F7`, Lavender `#DCCBFF`, Cyan `#00BFEF`, Ion `#3A7BFF`, Violet `#8B5CFF`), the surface hierarchy page > white glass card > recessed input, ribbon gradient on primary buttons, light terminal/browser in silver, Brain 3D canvas stays dark.
- Harness forcing: before page load do `localStorage.setItem('permagent-theme', 'dark'|'aurora'|'silver')` (Playwright `addInitScript` or `context.addInitScript`); or call `setTheme` only from inside the bundle. `system` additionally needs `page.emulateMedia({colorScheme})`. Increase/reduce toggles: `html[data-reduce-transparency]` is set by the native bridge only (browser keeps glass on).

## 7. Separate chrome modules

All three are geometry/fill helper modules (not materials) with tests that freeze numbers and forbid literal colours; none paints a background itself, they supply padding/radius constants and `--pa-btn-*` CSS-var bundles that read theme tokens (`colors.fillHover`, `fillActive`, `textMuted`, `alpha(colors.danger, .2)`).
- `components/terminal/terminalChrome.ts` (73 lines): `CHROME_GEOM` paddings (tab 6/12, pop-out 6/8, new-tab 6/10, chip inset 8), `CHROME_RADIUS = concentric(radius.glass, radius.glass)`, `DROP_RADIUS`, `CHIP_RADIUS`, `dangerWash(colors)`, `chromeBareVars(colors, opts)`. Test `terminalChrome.test.ts`: numbers equal the pre-glass Tailwind values (42-58); `terminalReattach.ts` and the Terminal mount effect hashes byte-identical (66-115); PTY container stays opaque and unpadded (117-135); "glass language on chrome only" via `useGlass`, never names `backdropFilter` (137-150); PTY content layer opaque (151); zero hardcoded colour/rgba/boxShadow (158); concentric radii; pending-prompt chip opaque elevated not second glass (194); shared Tooltip. The content colour comes from `xtermTheme.ts:91` (`bgDeeper`, aurora `THEME_GRADIENTS.aurora.shell`) and `Terminal.tsx:781`, `TerminalManager.tsx:578/588/724` (`colors.bg`); the pane must stay opaque and flush-sized.
- `components/browser/browserChrome.ts` (74 lines): `CHROME_GEOM` (toolbar 8/12, bookmarks 4/12, status 4/12, tab 6/12), `ADDRESS_RADIUS = radius.sm`, `CHIP_RADIUS` concentric under it, `dangerWash`, `chromeBareVars`. `browserChrome.test.ts`: geometry freeze (40-64); the `syncBounds` body is hash-frozen because the native webview rect is derived from `containerRef` (66-101, do not add padding to `containerRef`); chrome uses `useGlass`, never `backdropFilter`; page content layer opaque (`Browser.tsx:1470/1659` `colors.bg`); no literal colours; saved-tabs menu opaque elevated (160). Native child webview sits on top of the DOM, so glass behind it is impossible.
- `components/world/hudChrome.ts` (77 lines): `HUD_GEOM` (panel 300 wide, inset 16, pads), `HUD_PANEL_RADIUS = radius.glass`, concentric inner/pill radii, `hudTransition(reduceMotion)`, `hudBareVars`, `hudCaption` (mono, `textSize.micro`). HUD panels are the one sanctioned glass-over-content (canvas = content, one glass plane per panel, D1/D2). `hudChromeTokens.test.ts` (80-110): no literal hex/rgba/inline radius/shadow in the owned chrome file list, which the test names so the scan cannot shrink. Remaining world `backdrop-filter` debt is in `backdropFilter.test.ts` LANE_OWNED.
- Not bypassing tokens, but they constrain a facelift: do not alter these paddings (they set native webview / PTY rects), and keep content panes opaque.

## 8. Screenshot harness and the "before" set

`ui/command-center/scripts/glass-shots/` (see its README). One command: `ui/command-center/scripts/glass-shots/run.sh <out-dir>`.
- Engine: Playwright WebKit. The repo's `playwright` 1.62.1 wants webkit-2336 which is NOT installed; installed is webkit-2272, which matches `playwright-core@1.59.1` (npm package only, 11 MB, kept in `~/Developer/.permagent-glass-scratch/pw`; no browser download). `shots.mjs` auto-picks a library whose WebKit revision is installed.
- Target: the built bundle (`vite build`) served at `/ui/` by an isolated `permagentd` (release build 20261124-6d8768eaf, `env -i`, throwaway HOME and `PERMAGENT_PATH_ROOT` under `~/Developer/.permagent-glass-scratch/`, port 3077, `PERMAGENT_UI_DIR`). The UI finds the hub same-origin (`api.ts`: API base is `''` in a browser) with the bearer token from `localStorage['permagent-daemon-token']`, which the harness injects with `addInitScript`. The vite dev server is deliberately not used: its proxy table hardcodes `localhost:3001`.
- Fixtures (`seed.sh`): 3 projects with 15 cards, 6 people, 3 meetings with attendees, 3 chats. Fake names, `example.test` emails.
- Native material simulation (`--mode native`): sets `html.native-vibrancy`, clears the inline html background (the anti-flash script paints it), and puts a fixed blurred (34px), 1.9x-saturated, theme-tinted wallpaper behind the transparent page. Backdrops `backdrops/bright.jpg` and `dark.jpg` are generated locally (`gen-backdrops.mjs`, 41 KB and 44 KB). `--mode browser` shoots the opaque page a phone gets.
- Output: `<out>/<backdrop>-backdrop/<theme>/<surface>.png` at 1280x800 @2x, `manifest.json`, `index.html` contact sheet; `node contact.mjs <after> <before>` writes `compare.html`.
- Before set: 52 surfaces x dark, aurora, silver = 156 shots in `docs/design/glass-facelift-20261124/before/` (143 MB, git-ignored; regenerate with the command above). Skipped by default as sensitive: Settings Devices, API keys, Privacy & data.
- Not captured (listed in `manifest.json` / contact sheet): goal detail modal, decision inbox (no fixtures), terminal and browser panes (native webviews), call-offer rail / recorder, provider modals, World sub-places, toast stack and the `activePanel=skills` overlay (store-only), boot unpaired is captured but the pairing QR page is not (needs a minted claim).
- Observed in the before set: only the sidebar rail shows the material; everything right of it is opaque in all three themes (section 5 offenders 1 and 2).
