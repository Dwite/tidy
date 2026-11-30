# SpringBoard icon state: format spec and pitfalls (input for tidy phase 3)

Status: read-only research, written 2026-11-30. Nothing here was run against a phone.
Every claim has a source. Anything I inferred is tagged `[inf]`.

## 0. How to read this document

### 0.1 Sources and pinned commits

Local clones are in `%TEMP%\tidy-ref\` (Git Bash path `/tmp/tidy-ref/`). All are read-only shallow clones.

| Key | Repo | Commit | Licence | Notes |
| --- | --- | --- | --- | --- |
| IS | https://github.com/YakupEmreYerli/IconShuffle (Python, pymobiledevice3) | `2c0c83f` main | MIT | Paths below are relative to `src/ios_homescreen/` unless they start with `docs/`, `tests/`, `CONTRIBUTING.md`, `CHANGELOG.md`. |
| RJ | https://github.com/rejig-app/rejig | `a0b6a97` | MIT | `patches/*.patch` apply to an older IS commit `9764954`. Several are now upstream in IS main (see 0.3). |
| ID | https://github.com/jkcoxson/idevice (Rust) | `c8fff6d` | MIT | Paths relative to `idevice/src/` unless `ffi/`, `tools/`. |
| IDB | https://github.com/facebook/idb | `6109eb2` | MIT | `FBDeviceControl/Services/`. |
| UJ | https://github.com/chungty/unjiggle | `cc85f6e` main; PR #4 is OPEN, unmerged | see repo | PR #4 by `Lxxyx`: https://github.com/chungty/unjiggle/pull/4 |
| HM | https://github.com/kats1123/homescreen-mcp | `1bf46f6` | MIT | Not on the task list, but RJ's `widget-ids` and `pinned-gaps` patches credit it as their source. It is the only source for the `ignored`/pins wire details. |

I did not review `rejig/patches/mcp-companion.patch` or the Rejig MCP server (not about the wire format).

### 0.2 Evidence tags

| Tag | Meaning |
| --- | --- |
| `[dev]` | The source author says they saw it on a real iPhone. I did not reproduce it. |
| `[sim]` | The source author saw it in an iOS Simulator (SpringBoard code, not a phone). |
| `[code]` | I read the code. It states what the code does, not that iOS behaves that way. |
| `[fake]` | Behaviour of a test double the author wrote. It is the author's model, not evidence. |
| `[inf]` | My inference. Needs a phone to confirm. |

Citation form: `KEY path:line`. For patches, line numbers are lines of the `.patch` file.

### 0.3 What is upstream already

IS main already contains the Rejig fixes for offloaded apps, Wi-Fi reconnect, widget reflow tolerance, web-clip tolerance, hidden helpers, the gaps notice and the extra-icon kind (IS `CHANGELOG.md` entries 0.1.1, 0.1.2, 0.1.3; `docs/reference.md:369-371`). It does NOT contain Rejig's `widget-ids`, `pinned-gaps`, `written-pins` or the fail-closed `device-identity` check. I checked: `ui/session.py` in IS main only uses the UDID for caches (`ui/session.py:420-431`), and the CLI check is fail-open (`cli.py:882`).

### 0.4 iOS versions covered by the evidence

All device evidence is iOS 26.x or 27.x (iPhone 15 on iOS 26 and 27, iPhone 15 Pro iOS 26.7.1 and 27.0, iPhone 16 Pro iOS 27.0.1, iPhone 17 Pro/Pro Max iOS 26.6.2 and 27.0.1, simulators 26.5 and 27.2). There is no evidence for iOS 17 or 18 behaviour of the icon-state write. See section 11 and 15.

---

## 1. Service and wire protocol

### 1.1 Service names

- Lockdown service: `com.apple.springboardservices` (ID `services/springboardservices.rs:34-38`; IDB `SpringboardServicesClient.swift:46`). `[code]`
- RSD service (iOS 17+ tunnel): `com.apple.springboardservices.shim.remote`, after an `RSDCheckin` exchange (ID `services/springboardservices.rs:371-380`, ID `lib.rs:313-355`). `[code]`
- Apps list: `com.apple.mobile.installation_proxy` (not read by me in ID; IS uses it, IS `device.py:200-241`).

### 1.2 Framing

- Each message is a 4-byte big-endian length, then a plist (ID `lib.rs:363-379`). `[code]`
- `idevice` sends XML plists (`to_writer_xml`, ID `lib.rs:369`). It can read XML or binary (`plist::from_bytes`, ID `lib.rs:611-621`). A binary sender `send_bplist` exists but is unused and private (ID `lib.rs:~385-402`). `[code]`
- IS stores backups as binary plist (IS `state.py:60-70`, `CONTRIBUTING.md:191-192`). What pymobiledevice3 sends on the wire I did not check. `[inf: unknown]`

### 1.3 Commands

| Command | Request keys | Reply | Source |
| --- | --- | --- | --- |
| `getIconState` | `formatVersion`: string, `"2"` | A list (v2) or a dictionary with `error`/`Error` on failure | ID `springboardservices.rs:123-148`; IDB `SpringboardServicesClient.swift:98-103` |
| `setIconState` | `iconState`: list or dictionary. Optional `formatVersion` | Often none. IDB reads exactly 4 bytes after sending | ID `springboardservices.rs:185-224`; IDB `SpringboardServicesClient.swift:105-119`; IS `device.py:243-282` |
| `getIconPNGData` | `bundleId` | `{pngData: data}` | ID `springboardservices.rs:77-94` |
| `getHomeScreenIconMetrics` | none | dictionary | ID `springboardservices.rs:360-368` |
| `getHomeScreenWallpaperPNGData` | none | PNG data | IS `device.py:313-326` (via pymobiledevice3). NOT in `idevice` |
| `getWallpaperPreviewImage` | `wallpaperName`: `homescreen` or `lockscreen` | `{pngData}` | ID `springboardservices.rs:244-296`; IDB `SpringboardServicesClient.swift:133-143` |
| `getInterfaceOrientation` | none | `{interfaceOrientation: 1-4}` | ID `springboardservices.rs:316-341` |

Facts about specific commands:

- `formatVersion` must be passed as a string. IS reads `"2"` (IS `device.py:192-194`). IDB sends `"\(formatVersion)"` and reads 2 (IDB `SpringboardServicesClient.swift:93-103`). ID's own test uses `Some("2")` (`tests/src/springboard.rs`). `[code]`
- A write-side `formatVersion` key exists in `idevice` (`set_icon_state_with_version`, ID `springboardservices.rs:211-224`). No source says what it does on a phone. `[inf: unknown]`
- `getWallpaperPreviewImage` conflict. ID calls it "a rendered preview of the home screen wallpaper" (`springboardservices.rs:226-243`). IS says it returns a screenshot of the home screen with icons and badges, so it is not usable as a background (IS `CONTRIBUTING.md:90-92`). IS uses `getHomeScreenWallpaperPNGData` instead, and says iOS 27 over Wi-Fi drops that request (`ConnectionTerminatedError` on 27.0.1) (IS `CONTRIBUTING.md:87-92`, `device.py:37-39`). `[dev]` Treat the wallpaper as optional decoration with a short timeout.
- `getIconPNGData` returns `None`/error for web clips, web apps and widgets (IS `device.py:284-311`, IS tests `fakes.py` icons()). `[dev]`/`[fake]`
- `getHomeScreenIconMetrics` keys used by HM: `homeScreenIconColumns`, `homeScreenIconRows`, `homeScreenIconDockMaxCount`, `homeScreenIconFolderColumns`, `homeScreenIconFolderRows` (HM `homescreen/model.py:29-50`). `[code]` I have not seen a real reply. `[inf: unverified]`

### 1.4 The reply to `setIconState`

- ID `set_icon_state` sends and returns. It never reads a reply (ID `springboardservices.rs:185-193`). `[code]`
- pymobiledevice3's `set_icon_state` waits for a reply with no time limit, and SpringBoard often sends none. IS therefore sends the plist on the raw connection, waits `REPLY_TIMEOUT = 3 s` for a reply, treats silence as "unknown", and always closes the connection (IS `device.py:34-36`, `243-282`; `CONTRIBUTING.md:183-190`). `[dev]`
- IDB expects exactly 4 reply bytes and errors if it gets fewer (IDB `SpringboardServicesClient.swift:23,108-119`). So on some iOS versions a 4-byte reply exists. What the 4 bytes are is unknown. `[inf]` They look like a zero length prefix.
- Consequence for tidy `[inf]`: never reuse a connection after `setIconState`. A late reply could be read as the answer to the next command. IS opens a new service connection for every read (IS `device.py:180-190`).
- A reply proves nothing. Success is a fresh-connection re-read that matches the plan (IS `CONTRIBUTING.md:189-190`).

---

## 2. The read: `getIconState`

### 2.1 Version 2 shape

`getIconState` with `formatVersion: "2"` returns a list:

```
[
  [dock item, ...],       // index 0: the dock
  [page 1 item, ...],     // index 1..: home screen pages, in order
  [page 2 item, ...],
]
```

Source: IS `state.py:1-6,195-201`; IDB `SpringboardIconLayout.swift:355-358` ("Page 0 is the dock"); UJ `device.py:3-9`. `[dev]`

Every element of the list is a list of item dictionaries. Item order in a page is screen order: left to right, then top to bottom (IS `docs/reference.md:113-116`). `[dev]`

What the read does NOT contain (all `[dev]` unless stated):

| Missing | Evidence |
| --- | --- |
| The App Library (`ignored`). It is write-only. | HM `README.md` "Why other tools dump App Library apps"; IS `CONTRIBUTING.md:162-167`; RJ `README` + `CONTEXT.md` |
| Empty cells and gaps between icons. A read gives each page as an ordered list with no cell positions. Checked with `formatVersion` omitted and 1 to 4 on iOS 26.7.1. | RJ `patches/gaps-notice.patch:1-9`; HM `README.md` "Gaps and hidden pages"; HM `tools/sbhelper/README.md:34-38` `[sim]` |
| Hidden pages. They read as normal pages. | IS `docs/reference.md:359-361` (checked on iOS 27.2); IS `docs/agent-guide.md:131-132` |
| Today View, Lock Screen widgets | IS `docs/reference.md:362-363` |
| Page ids and `listMetadata` | HM `tools/sbhelper/README.md:36-38` `[sim]` |

### 2.2 Other format versions

- IS also reads `"3"` and keeps it in read snapshots "for reference" as `raw_state_v3` (IS `device.py:196-198`, `snapshots.py:52-73`). I found no source that says what v3 contains on a real phone. The IS test double returns `{formatVersion: 3, iconState: <list>}` (IS `tests/fakes.py:72-73`). `[fake]` Do not rely on that shape.
- With `formatVersion` omitted, and with 1 to 4, the result is the same ordered-list information with no gaps (RJ `gaps-notice.patch:3-6`). I found no statement of the exact shape for the omitted case. `[inf: open question 1]`
- On-disk form (simulator `IconState.plist`, also what `setIconState` imports): a dictionary with `buttonBar`, `iconLists`, `ignored`, and optionally `listUniqueIdentifiers`, `listMetadata`, `today`. Source: HM `homescreen/device.py:107-124,150-170`; HM `tools/sbhelper/README.md:27-41` `[sim]`.
- Legacy dictionary form is also seen when parsing (`buttonBar`/`iconLists`/`ignored`): IS `state.py:199-201`; UJ `device.py:241-260`.

### 2.3 Date and bytes values

- Items carry `datetime` (`iconModDate`) and `bytes` (`iconData` for web clips) values. JSON loses them, so IS stores plist (IS `snapshots.py:1-5`, `state.py:60-70`, `CONTRIBUTING.md:191-192`). `[code]`
- `idevice` `get_icon_state` calls `truncate_dates_to_seconds` on the result (ID `springboardservices.rs:145`, `utils/plist.rs:1-51`). The doc comment says this is needed "for compatibility with iOS devices that reject high-precision date formats" (`utils/plist.rs:8-9`). `[code]`
  - So a read through `idevice` does not return the sub-second part of the dates. It is not a byte-exact copy of what the phone sent.
  - Whether iOS really rejects fractional dates on write, and whether the missing precision matters, is unverified. `[inf: open question 3]`
  - `set_icon_state` does not truncate. A value built by tidy must carry second-precision dates itself.

---

## 3. Item taxonomy

All keys below are the ones the sources name. Nothing guarantees that the list is complete, so tidy must keep unknown keys (section 8).

### 3.1 Classification order used by IS

IS decides in this order (IS `state.py:84-142`):

1. Folder: `listType == "folder"` OR `iconType == "folder"`.
2. Widget or stack: `elementType == "widget"` OR `iconType == "custom"`.
3. Web clip: has key `webClipURL`.
4. Web app: not the above, has `bundleIdentifier` and `displayIdentifier`, and they differ.
   - Extra icon: a web app whose `bundleIdentifier` is not `com.apple.mobilesafari` (IS `state.py:119-129`; RJ issue 6 via IS `CHANGELOG.md` 0.1.2).
5. App: everything else.

Cross-source warnings about this order:

- UJ: on iOS 26, widgets, Smart Stacks and some apps also carry an `iconLists` key, often an empty list. `iconLists` alone must not make an item a folder (UJ `device.py:79-95`). IS does not use that key to detect folders, so it is safe (IS `state.py:84-87`). `[dev]`
- IDB treats `elementType == "appPredictions"` as a widget ("Siri Suggestions") (IDB `SpringboardIconLayout.swift:212-219`). IS's `is_widget` only matches `elementType == "widget"` or `iconType == "custom"`, so an `appPredictions` item without `iconType: custom` would be classified as an app with 1 cell. `[inf]` Tidy must treat any item with `elementType` set as a widget-like opaque item and keep it.
- UJ treats widget as `iconType == "widget"` OR `elementType == "widget"` OR (`elements` and `iconType == "custom"`) (UJ `device.py:70-77`).
- Old states use `iconType: folder`; modern ones use `listType: folder` (UJ `device.py:79-95`; IS `state.py:275-289`).

### 3.2 App (normal)

Keys seen: `bundleIdentifier`, `displayIdentifier`, `displayName`, `bundleVersion`, `iconModDate`, sometimes `iconType: "app"` (IS `tests/samples.py:13-22,39-46` `[fake]` shaped from real reads; UJ `device.py:1-9`; HM `homescreen/device.py:50`).

Identity: `displayIdentifier` wins, else `bundleIdentifier` (IS `state.py:145-158`). For a normal app both are the same string.

### 3.3 Offloaded app and placeholders

- Offloaded app (icon on the page, binary removed): only `displayIdentifier` (+ `displayName`), no `bundleIdentifier` (IS `tests/samples.py:25-27` `[fake]`; IS `model.py:127`; RJ `offloaded-apps.patch:1-10,55-64`). `[dev]`
- Installation Proxy marks them `IsDemotedApp`. Placeholders (offloaded apps and apps still downloading) are returned only when the lookup asks `ShowPlaceholders: true` (IS `device.py:20-30,207-220`; RJ `offloaded-apps.patch:1-10`; RJ `tests/test_offloaded_apps.py:25-51,69-77`). `[dev]`
- A downloading app is `IsPlaceholder: true` but `IsDemotedApp: false`. It is written in the normal two-key form, not the offloaded form (RJ `tests/test_offloaded_apps.py:196-204`). `[fake]`
- Conflict on meaning: UJ calls an item with a `displayIdentifier` and no `bundleIdentifier` a "pinned icon": "a web shortcut or an App Clip", and never moves it (UJ `device.py:96-132`). IDB names the same shape `appLibrary` (IDB `SpringboardIconLayout.swift:229-238`). IS/RJ say offloaded app. They can all be true, since the shape is the same. Tidy should key on the shape (no `bundleIdentifier`), not guess the cause.

### 3.4 Web clip (Safari bookmark on the Home Screen)

Keys: `displayIdentifier` (hex id), `displayName`, `webClipURL`, `iconModDate`, `iconData` (bytes) (IS `tests/samples.py:30-36` `[fake]`, `state.py:97-98`). Web clips are not installed apps, so Installation Proxy cannot list them and a read never reports them in `ignored` (HM `README.md`, "Web clips in the App Library").

### 3.5 Safari web app and extra icon (iOS 26+)

`{"bundleIdentifier": "com.apple.mobilesafari", "displayIdentifier": "<UUID>", "iconType": "app"}`. It is not Safari and must not count as Safari being on screen (IS `state.py:105-116`, `docs/reference.md:154`). An "extra icon" is the same shape with an installed app's own bundle id (IS `state.py:122-129`, `CHANGELOG.md` 0.1.2). `[dev]`

### 3.6 Widget (single)

Keys: `elementType: "widget"`, `iconType: "custom"`, `bundleIdentifier` (the widget EXTENSION's id), `containerBundleIdentifier` (the app), `widgetIdentifier`, `displayIdentifier` (a UUID), `gridSize` (`"small"`, `"medium"`, `"large"`, `"extraLarge"`), and for a configured widget `userSelectedElementIdentifier`; `uniqueIdentifier` may be absent in a read (IS `tests/samples.py:48-66`, `model.py:78-107`, `state.py:28`; RJ `widget-ids.patch:1-11`; HM `homescreen/device.py:94-99`). `[dev]`/`[fake]`

- Two widgets from the same extension share `bundleIdentifier`. Only `displayIdentifier` tells them apart (IS `CONTRIBUTING.md:179-182`).
- Over USB a single widget's `uniqueIdentifier` is not exported. A configured widget shows its element id only as `userSelectedElementIdentifier` (HM `homescreen/device.py:94-99`; RJ `widget-ids.patch:1-11`). See pitfall P12.

### 3.7 Widget stack (Smart Stack)

Keys: `iconType: "custom"`, `displayIdentifier` (UUID), `gridSize`, `elements: [ {uniqueIdentifier, bundleIdentifier, containerBundleIdentifier, widgetIdentifier}, ... ]`, `userSelectedElementIdentifier` (names the element on show) (IS `tests/samples.py:69-76,181-222` `[fake]`; IS `model.py:78-107`). A stack has no `elementType` in the IS sample. `[fake]`

For a stack, `userSelectedElementIdentifier` is the visible element, not an alias of an id. Tidy must not copy it into `uniqueIdentifier` (RJ `widget-ids.patch:14-30`, RJ `tests/test_widget_ids.py:57-62`). Also, `userSelectedElementIdentifier` is dropped by SpringBoard on a write (iOS 27.0.1) (IS `state.py:346-347`, `docs/reference.md:366-368`), so a stack's chosen widget may reset after any write. `[dev]`

### 3.8 Folder

Written and (on modern iOS) read as:

```
{ "listType": "folder", "displayName": "<name>", "iconLists": [ [ item, ... ], [ item, ... ] ] }
```

- `iconLists` is a list of folder pages. Each page is a list of items. Folders can have several pages (IS `state.py:177-178`, `docs/reference.md:128`).
- Folders cannot hold folders or widgets (IS `state.py:441-469`; HM `README.md` Validation; UJ n/a).
- Folders have no id on the device. IS invents `folder-N` per read and matches by name or content (IS `model.py:110-123,232-262`).
- A folder that still has its default name may come back with NO `displayName` and a `defaultDisplayName` instead (HM `homescreen/device.py:52-57`). `[dev]` IS uses `str(item.get("displayName", ""))` in comparisons (IS `state.py:333-337`), which is consistent only if the write copy keeps the key absent.
- Folder page capacity: HM assumes 9 per folder page on iPhone (HM `homescreen/model.py:25,38`, `README.md`). IS has no folder-page capacity check at all (IS `state.py:441-469`). `[inf: open question 10]`
- Folders may sit in the dock in principle (IS's dock check accepts any non-widget item, `state.py:482-483`) `[inf]`.

### 3.9 Page and dock containers

- Dock: list of up to 4 items on iPhone (IS `state.py:26,480-481`). Widgets are not allowed in the dock (IS planner; HM `homescreen/model.py:402,425`).
- Page: list of items. Empty pages are not kept by SpringBoard (IS `docs/reference.md:377-378`). Planner drops them before writing (IS `model.py:277-283`).

### 3.10 Items as bare strings

- A bare non-empty string is accepted as an app id by IS (IS `state.py:152-153,229-233,441-445`).
- HM sends apps and web clips in the write as bundle-id/identifier strings (HM `homescreen/device.py:69-77,107-111`). HM's simulator note: "Apps must be bundle-id strings, or SpringBoard saves the dicts verbatim" (HM `tools/sbhelper/README.md:31-33`). `[sim]`
- IS sends the dictionaries it read, and reports success on iOS 26 and 27 (IS `docs/reference.md:382`). `[dev]` Both claim to work. They disagree on form. `[open question 4]`

---

## 4. Device grid sizes and limits

| Limit | Value | Source |
| --- | --- | --- |
| iPhone page grid | 4 columns x 6 rows = 24 cells | RJ `pinned-gaps.patch:120` (`GRID_COLUMNS, GRID_ROWS = 4, 6`); IS `state.py:20-21` ("6x4") |
| Dock | 4 items | IS `state.py:26`; HM `homescreen/model.py:24` |
| Pages | at most 15; SpringBoard drops the rest of a write (iOS 27.2) | IS `state.py:23-24`, `CHANGELOG.md` 0.1.3 `[dev]` |
| Widget size in cells | small 4 (2x2), medium 8 (4x2), large 16 (4x4), extraLarge 16 (4x4) | IS `state.py:28`; RJ `pinned-gaps.patch:122` (shapes) |
| Unknown `gridSize` | IS raises an error | IS `state.py:181-189` |
| Folder page | 9 icons on iPhone (HM); not checked by IS | HM `homescreen/model.py:25`; IS none |
| iPad | 5 x 6, dock of 26 (as HM reports it), 16 per folder page; iPad widget sizes do not map to the icon grid | HM `README.md` Limitations, `homescreen/model.py:29-31` |
| Metrics | read from `getHomeScreenIconMetrics` | HM `homescreen/model.py:40-50` |

Notes:

- IS counts cells linearly (sum of cells per page, max 24). A page can pass that and still not fit, because placement is 2-D. RJ's `place_page` does the 2-D fit, row by row, with footprints (RJ `pinned-gaps.patch:134-196`). `[code]`
- IS says iPads have not been tested (IS `docs/reference.md:379`).
- All iPhone evidence is for the 4 x 6 grid. Larger iPhones may report other metrics. `[inf]` Read metrics at runtime and compare to the defaults.

---

## 5. The safe write payload

### 5.1 Exact shape

The only safe form is a dictionary with three keys (IS `state.py:1-5,33,292-311,549-556`; IS `CONTRIBUTING.md:162-167`):

```
{
  "buttonBar": [ item, ... ],                 // dock
  "iconLists": [ [ item, ... ], ... ],        // pages, no empty pages
  "ignored":   [ "com.apple.tips", ... ]      // every installed User/System app NOT on screen
}
```

Sent as `{"command": "setIconState", "iconState": <that dictionary>}` (IS `device.py:261`).

Optional, only when writing gaps (RJ `pinned-gaps.patch`, HM `homescreen/device.py:107-127`):

```
  "listUniqueIdentifiers": [ "<UUID>", ... ],        // one per page, uppercase UUID, distinct
  "listMetadata": {
    "<page UUID>": {
      "fixedLocations": { "<item id>": <cell 0-23>, ... },
      "fixedLocationsGridColumns": 4,
      "fixedLocationsGridRows": 6
    }
  }
```

### 5.2 How `ignored` is computed

Recompute it at write time, not from the earlier read (IS `CONTRIBUTING.md:171-172`; IS `workflow.py:213-232`).

1. Installed apps = Installation Proxy `Lookup` with `ApplicationType: "Any"`, `ShowPlaceholders: true`, `ReturnAttributes: [CFBundleIdentifier, CFBundleDisplayName, CFBundleName, ApplicationType, SBAppTags, IsDemotedApp]` (IS `device.py:20-30,213-222`). Keep entries with `ApplicationType` of `User` or `System` only (IS `device.py:229-241`, `state.py:35,261-267`).
2. On-screen ids = ids of items of kind "app" in the dock, pages and folder pages, using `displayIdentifier` first (IS `state.py:229-251`). Widgets, web clips and web apps add nothing (IS `state.py:240-244`).
3. `ignored = sorted(installed ids not in on-screen ids)` (IS `state.py:306-310`).
4. No id may be in both lists. IS refuses the write if so (IS `state.py:500-505`). UJ PR #4 silently drops such entries instead (UJ PR #4 `device.py`, `icon_state_for_write`).

Conflict about hidden apps. IS keeps hidden system services (`SBAppTags` contains `hidden`) in `ignored` ("about 200 System apps are hidden services ... They still belong in ignored") (IS `CONTRIBUTING.md:168-170`, `device.py:200-206`). HM does the opposite: its library list is "installed apps minus apps on screen, minus hidden and system-only apps" (HM `README.md`; `homescreen/device.py:178-183,288-299`). Both report working on 26.x/27.x. `[open question 5]`

Extra "helper" apps SpringBoard drops: `com.apple.NanoUniverse.AegirProxyApp`, `com.apple.sidecar` (IS `device.py:31-33`, iOS 27.2 `[dev]`). HM adds more: `com.apple.FTMInternal`, `com.apple.Posters.ImagePlaygroundPosterApp`, `com.apple.PreviewShell`, `com.apple.TVRemoteApp`, `com.apple.webapp`, `com.apple.appleseed.FeedbackAssistant` (iOS 27.0.1 / 26.6.2) (HM `homescreen/device.py:178-183`). Placing one of these in a page makes SpringBoard drop it, so verification fails and the write rolls back (IS `planner.py:232-243`).

### 5.3 Item forms inside the payload

| Item | Write form | Source |
| --- | --- | --- |
| Existing item | The dictionary from the read, deep-copied. All keys kept | IS `state.py:275-289`, `CONTRIBUTING.md:175-178` |
| App new to the screen | `{"bundleIdentifier": id, "displayIdentifier": id}` | IS `planner.py:222-230` |
| Offloaded app new to the screen | `{"displayIdentifier": id}` | RJ `offloaded-apps.patch:55-64`, `tests/test_offloaded_apps.py:186-194` |
| Folder | `listType: "folder"`, `iconType` removed, folder pages normalised recursively | IS `state.py:275-289` |
| Single configured widget | add `uniqueIdentifier = userSelectedElementIdentifier` if `uniqueIdentifier` is missing and no `elements` | RJ `widget-ids.patch:18-38`; HM `homescreen/device.py:94-99` |
| Widget stack | unchanged | RJ `widget-ids.patch:14-30` |
| Web clip, web app | unchanged dictionary | IS `CONTRIBUTING.md:175-178` |

### 5.4 What goes wrong with other payloads

| # | Payload | Result | Source |
| --- | --- | --- | --- |
| W1 | List form `[dock, page, ...]` | SpringBoard turns it into `{buttonBar, iconLists}` only. Every installed app not mentioned is appended to the end of the Home Screen, including App Library apps and Apple stock apps. A no-change write moved 33 apps onto pages. | IS `CONTRIBUTING.md:162-164`; HM `README.md` + `tools/sbhelper/README.md:28-30` `[sim]`; UJ PR #4 body `[dev]` (iOS 27.0) |
| W2 | Dictionary with `ignored` missing or short | Same as W1 for every app left out | IS `CONTRIBUTING.md:164-165`; HM `sbhelper/README.md:31-33` |
| W3 | `ignored` lists User apps only | Stock apps (Tips, Mail, Watch, ...) come back | IS `CONTRIBUTING.md:165-167`; UJ PR #4 body |
| W4 | `ignored` misses offloaded or downloading apps (no `ShowPlaceholders`) | They are put on a page | RJ `offloaded-apps.patch:1-10` `[dev]` |
| W5 | Folder with `iconType: "folder"` | Silently dropped, no error | IS `CONTRIBUTING.md:173-174`; UJ PR #4 body `[dev]` iOS 27 |
| W6 | More than 15 pages | Pages after 15 are dropped (iOS 27.2) | IS `state.py:23-24` |
| W7 | Page over 24 cells | The test double spills to a new page `[fake]`. Real behaviour not stated. IS refuses before writing | IS `state.py:491-492`, `tests/fakes.py` |
| W8 | A web clip or Safari web app left out | iOS puts it back: on a new last page (iOS 27, IS) or in the first free spot on a page (iOS 26.6.2, HM). The readback then fails and the write is rolled back. HM works around this by sending known web clips in `ignored` | IS `CONTRIBUTING.md:220-223`; HM `README.md` "Web clips in the App Library" |
| W9 | A hidden helper app placed on a page | SpringBoard drops it. Verification fails | IS `device.py:31-33`, `planner.py:232-243` |
| W10 | Configured single widget written without `uniqueIdentifier` | SpringBoard saves it with a new/no id. Its settings are orphaned | HM `README.md` "Widgets keep their settings" (iOS 27.0.1); RJ `widget-ids.patch:1-11` (iOS 26.5 sim: a new id on every write) |
| W11 | Any write without `listMetadata`/pins | Every gap closes, even on pages that were not touched | HM `README.md` "Gaps and hidden pages", `sbhelper/README.md:36-38`; RJ `gaps-notice.patch:1-9` (iPhone 15 Pro, iOS 26.x, two dock-only writes) |
| W12 | App left out of both `iconLists` and `ignored` | Put on a page | HM `sbhelper/README.md:31-32` `[sim]` |
| W13 | Using pymobiledevice3 `set_icon_state`/`reload_icon_state` | `reload_icon_state` writes the list form (W1). `set_icon_state` waits forever | IS `device.py:81-84`, `CONTRIBUTING.md:183-188` |
| W14 | Two writers at once | Each takes the other's layout for a failed write and rolls back over it | IS `workflow.py:133-141` |

### 5.5 Safe write sequence (as IS does it)

IS `workflow.py:171-299`:

1. Take a cross-process write lock per backup folder (`workflow.py:133-168`).
2. Read layout (v2) and installed apps (`workflow.py:211-215`).
3. Save a binary-plist backup of the read as is, with device details (`workflow.py:216-220`; `snapshots.py:76-84`).
4. Drift check: plan carries `source_fingerprint`. If it differs from the fresh read, stop (`layout_changed`) unless forced (`workflow.py:222-229`).
5. Build payload. Validate at the device boundary (`workflow.py:231-232`; `device.py:251-256`; `state.py:549-556`).
6. Send with a time limit. Wait at most 3 s for a reply. No reply is not an error (`workflow.py:120-130`, `device.py:243-282`).
7. Verify: re-read on a NEW connection up to 6 times, 3 s apart. Read failures count as "not matching yet" (`workflow.py:53-58,90-107`).
8. If not verified, write the backup back as a safe payload and verify that too (`workflow.py:273-299`). Result is `applied`, `rolled-back` or `rollback-failed`.

Over Wi-Fi a layout write can drop the whole tunnel. IS then closes the device, reopens a tunnel pinned to the same UDID, and rereads (IS `device.py:162-178`, RJ `wifi-reconnect.patch:1-5`, RJ `tests/test_wifi_reconnect.py:30-60`). If the UDID differs it refuses with `device_changed`. `[dev]`

---

## 6. Gaps and pins (empty slots)

- A read cannot show gaps. Gaps are stored per page as pinned cells: `listMetadata[<page id>].fixedLocations = {id: cell 0-23}` plus `fixedLocationsGridColumns/Rows` (HM `sbhelper/README.md:34-38` `[sim]`, iOS 27.2 simulator; writing verified on iOS 27.0.1 per HM `README.md` `[dev]`; RJ checked on the iOS 26.5 simulator, `pinned-gaps.patch:8-11`).
- Without pins in the write, all gaps close on all pages. Gaps made on the phone itself cannot be seen, so they close on the first write (HM `README.md`; IS `docs/reference.md:369-371`).
- A pinned page is read back in screen order (cell order), so a page with pins MUST be sent in screen order. Otherwise readback fails and the write rolls back (RJ `pinned-gaps.patch:1-11,157-196,232-258`; RJ `tests/test_gap_pins.py:1-6,56-67,119-129`). `[sim]`
- Only apps and web clips can be pinned in RJ. Folders have no device id. Which id a widget pin should use is unverified (RJ `pinned-gaps.patch:157-164`).
- Page ids in `listUniqueIdentifiers` are fresh uppercase UUIDs per write (RJ `pinned-gaps.patch:210-226`; HM `homescreen/device.py:121`). The count must equal the page count (HM `homescreen/device.py:62-65`).
- RJ's write gate accepts only keys `fixedLocations`, `fixedLocationsGridColumns`, `fixedLocationsGridRows` per entry, and refuses grids other than 4 x 6 (RJ `pinned-gaps.patch:229-251`, RJ `tests/test_gap_pins.py:131-151`).
- Because reads cannot confirm pins, RJ stores pins per phone (by UDID) bound to the page as the verifying read showed it (SHA-256 of canonical page), and gives them back only for pages that still read identically. A damaged or unsaved `pins.json` stops writes (RJ `written-pins.patch:1-17,240-352,370-480`). Backups carry the pins so Restore puts gaps back.
- RJ's order of events: a verified write with pins emits a warning "pinned spots could not be checked" (RJ `pinned-gaps.patch:371-377`).
- Hidden pages: unreadable and a write makes them visible (IS `docs/reference.md:359-361`; HM `README.md`).

---

## 7. What tidy must preserve

Rule: a layout edit changes only list order, list membership, and the few keys named in 5.3. Everything else on an item goes back unchanged.

### 7.1 Keep, byte-for-byte at the plist-value level

- Every existing item dictionary with every key, including keys the code does not understand: `iconModDate`, `bundleVersion`, `iconData` (bytes), `webClipURL`, widget element dictionaries, `containerBundleIdentifier`, `widgetIdentifier`, `gridSize`, `defaultDisplayName`, the empty `iconLists` that widgets carry (IS `CONTRIBUTING.md:175-178`, `state.py:275-289`; HM `README.md` "Nothing is rebuilt").
- Value types: date vs string, data vs string, integer vs real, boolean. A JSON round trip loses them (IS `snapshots.py:1-5`).
- Folder keys (`displayName` present or absent, `defaultDisplayName`, folder page structure and order) except the `iconType` to `listType` upgrade.
- Widget stack `elements` and `userSelectedElementIdentifier` as read.
- Web clips and web apps: unchanged. They cannot be created or removed by a write (IS `docs/reference.md:163-171`).
- Backups: the layout exactly as the phone reported it, plus device details (IS `snapshots.py:76-84`). If `idevice` is the reader, dates are already truncated to seconds (section 2.3).

### 7.2 Allowed changes

| Change | When | Source |
| --- | --- | --- |
| Remove `iconType: "folder"`, set `listType: "folder"` | Folder item | IS `state.py:283-289` |
| Add `uniqueIdentifier` from `userSelectedElementIdentifier` | Single configured widget with no `uniqueIdentifier`, no `elements` | RJ `widget-ids.patch:18-38` |
| New minimal item | An app that was in the App Library | IS `planner.py:222-230` |
| Offloaded form | A placeholder (`IsDemotedApp`) moved to a page | RJ `offloaded-apps.patch:55-64` |
| `ignored` recomputed | Every write | IS `state.py:292-311` |
| Page ids and `listMetadata` replaced | Writes that carry pins | RJ `pinned-gaps.patch:210-226` |

### 7.3 Open conflict: widget `iconLists`

HM strips the empty `iconLists` from widgets when it builds the write (HM `homescreen/device.py:92-100` `_modern`). IS and RJ keep it. Both report success. `[open question 6]`

---

## 8. Readback comparison

### 8.1 IS rules (the reference rules)

`canonical(state)` builds a structural key for dock and each page (IS `state.py:331-362`):

| Item | Key |
| --- | --- |
| Folder | `("folder", displayName or "", tuple(per folder page: tuple(child keys)))` |
| Widget or stack | `("widget", item_id, gridSize or "small", uniqueIdentifier, widgetIdentifier, containerBundleIdentifier, tuple of per-element (uniqueIdentifier, bundleIdentifier, displayIdentifier, widgetIdentifier, containerBundleIdentifier))` |
| Other | `(kind, item_id)` |

Left out on purpose: `iconModDate`, versions and all other metadata, `ignored`, `userSelectedElementIdentifier` (dropped by SpringBoard on write; Smart Rotate also changes it) (IS `state.py:346-347`, `CONTRIBUTING.md:224-225`).

`match_readback(read, target, before)` (IS `state.py:393-429`). It accepts exact equality, plus two iOS behaviours seen on iOS 27 `[dev]`:

1. Widget reflow: a page may hold its widgets in another order if all non-widget items keep their order and the multiset of widgets is equal. The result reports which widgets moved (warning `widgets_reflowed`).
2. Unknown web clips: web clips in the read that are in neither the target nor the pre-write read are ignored (warning `webclips_added`) (RJ issues 3 and 7 via IS `CHANGELOG.md` 0.1.2).

Everything else fails, including page count, dock, and order. Pages: the readback must have the same number of pages (empty pages do not exist).

### 8.2 Rejig's addition (widget ids)

For a single widget, the id is `uniqueIdentifier`, else `userSelectedElementIdentifier`, else none. A missing id matches anything; two different ids fail. Stacks keep strict element-id comparison. Fingerprints keep the exact id (RJ `widget-ids.patch:46-116`; RJ `tests/test_widget_ids.py:70-90,130-148`; RJ `tests/test_mcp_readback.py:1-8`, observed on iPhone 16 Pro iOS 27.0.1). `[dev]`

### 8.3 Other tolerances in other tools (not in IS)

- UJ accepts "iOS added an app" after a write: a plain loose page entry whose app is neither in the expected layout nor in the before-layout, and is the only icon of that app. It is reported, not rolled back. `ignored` is compared without the added app, because "iOS takes an app out of that list when it adds the app" (UJ `layout_engine.py:426-515`, function `ios_added_apps`). `[dev]` IS has no such rule, so IS would roll back.
- IDB compares only `displayIdentifier` lists per page and the page count, and warns that "iOS may add system entries" (IDB `SpringboardIconLayout.swift:415-435`). It ignores folders' contents. `[code]`
- Dock must match exactly in all tools.

### 8.4 Not checkable by readback

Gaps and pin spots (section 6), hidden pages, the chosen element of a stack, widget content. Report these as unverified.

### 8.5 Fingerprint

`fingerprint(state)` = SHA-256 of the canonical structure serialised as compact JSON (IS `state.py:432-435`). A plan carries the fingerprint of the read it was made from (IS `state.py:508-527`, `workflow.py:222-229`). The fingerprint is NOT device-bound (RJ `device-identity.patch:1-8`).

---

## 9. Device identity rules

- Identity is the UDID: lockdown `UniqueDeviceID` (IS `device.py:135-150`). With `idevice`: `UsbmuxdDevice.udid` from `get_devices` (ID `usbmuxd/mod.rs:199`), and `PairingFile.udid` (optional) (ID `pairing_file.rs:25-46`). RSD handshake `properties` is a map (ID `services/rsd.rs:30`) but I did not verify that it carries the UDID. `[inf]`
- IS backups record `name, model, ios_version, udid` and drop the Wi-Fi MAC (IS `snapshots.py:20-21,46-49`).
- IS main refuses a restore from another iPhone only when both UDIDs are known and different, and `--force` bypasses it (IS `cli.py:880-890`; MCP `mcp_service.py:372-390`). This is fail-open. `[code]`
- IS main's editor Apply and Restore do not check the UDID. They check only the fingerprint (RJ `device-identity.patch:1-8`; IS `ui/session.py` grep: UDID used for caches only).
- Rejig's rule (fail-closed) (RJ `device-identity.patch:1-8,79-94`; RJ `tests/test_device_identity.py:69-119`):
  - Apply and Restore write ONLY to the phone the layout or backup came from.
  - If either UDID is missing, nothing is written (`other_device`). Same if they differ.
  - The check happens after connecting and before any write. `force` for "overwrite edits made on the phone since the read" does not skip it.
  - A backup made without a recorded UDID cannot be restored.
- Wi-Fi reconnect: after a dropped tunnel, the new connection is pinned to the first UDID and compared (`device_changed`) (IS `device.py:162-178`, `389-393`; RJ `wifi-reconnect.patch:1-5`). USB failure never opens another phone (RJ `tests/test_wifi_reconnect.py:48-57`; wrong phone rejected and closed: `:58-`).
- With several phones paired or connected, refuse to guess. Ask for `--udid` (IS `docs/agent-guide.md:196`; RJ `README.md` "Use one iPhone at a time").
- Pins and caches are stored per UDID (RJ `written-pins.patch`; IS `ui/session.py:420-431`).

---

## 10. Transport: how `idevice` reaches SpringBoard

### 10.1 USB (usbmuxd)

1. Connect to usbmuxd. Default address: Unix socket `/var/run/usbmuxd` on unix, TCP `127.0.0.1:27015` elsewhere (ID `usbmuxd/mod.rs:83-85,146-150`). Override with env var `USBMUXD_SOCKET_ADDRESS` (`mod.rs:118-140`). `[code]`
2. `UsbmuxdConnection::get_devices()` (`ListDevices`, ID `usbmuxd/mod.rs:199`), pick one by UDID (`get_device`, ID `usbmuxd/mod.rs:225`).
3. `device.to_provider(addr, label)` gives an `IdeviceProvider` (ID `usbmuxd/mod.rs:494-504`).
4. `SpringBoardServicesClient::connect(&provider)` runs `IdeviceService::connect` (ID `lib.rs:99-127`): lockdown connect, `start_session` with the pairing file, `UniqueDeviceID` read, `start_service("com.apple.springboardservices")` to get a port and an SSL flag, `provider.connect(port)`, optional TLS session, `set_udid`, `lockdown.shutdown()`.
5. Pair record: `get_pair_record(udid)` through usbmuxd `ReadPairRecord` (ID `usbmuxd/mod.rs:240`). Fields are the lockdown pair record: certificates, keys, `SystemBUID`, `HostID`, `EscrowBag`, `WiFiMACAddress`, `UDID` (ID `pairing_file.rs:25-46,63-80`). On macOS the system keeps it. Nothing to store in the app. `[code]`

Cargo features needed `[code]`: `springboardservices`, `usbmuxd`, plus `installation_proxy` for the app list (ID `Cargo.toml:119-200`). Default TLS backend is `aws-lc` (`Cargo.toml:120`).

### 10.2 Wi-Fi on iOS 17+ (RemotePairing, RSD tunnel)

Lockdown over TCP port 62078 / `_apple-mobdev2._tcp` does not work: iOS 17+ answers and even validates the pairing, then closes every service on the first request (IS `CONTRIBUTING.md:200-203`, `docs/reference.md:302-304`). `[dev]` ID has an `mdns` module for `_apple-mobdev2` auth tags on iOS 26.4+ (ID `mdns.rs:1-79`) but IS says matching by that record never worked because it carries a private, changing MAC (IS `CONTRIBUTING.md:201-203`). `[open question 12]`

The working route, as IS does it with pymobiledevice3 and as ID provides the parts:

| Step | IS (pymobiledevice3) | ID module |
| --- | --- | --- |
| A. Turn on "Wi-Fi connections" in lockdown, over USB, once | `set_enable_wifi_connections` (IS `device.py:328-341`) | `LockdownClient::set_value(key, value, domain)` (ID `services/lockdown.rs:139`; its doc example uses domain `com.apple.mobile.wireless_lockdown`). The exact key for "Wi-Fi connections" is not in ID. `[inf]` |
| B. Create a RemotePairing record over USB, with no prompt | `RemotePairingLockdownService` (IS `transport.py:335-342`). Phone closes the channel when done; that is success (`RemotePairingCompletedError`) | `remote_pairing::RemotePairingLockdownService` on lockdown service `com.apple.dt.remotepairingdeviced.lockdown` (ID `remote_pairing/lockdown.rs:1-52`); `RpPairingFile::generate(host)`; `RemotePairingClient::connect(&mut file, pin_cb)`; `file.write_to_file(path)` (ID `tools/src/remotepairing_lockdown.rs` subcommand `pair`). PIN callback "should never fire" over trusted USB (same file). |
| C. Find the phone on the network | Bonjour `_remotepairing._tcp`, plus a direct connection to the last address and port (IS `CONTRIBUTING.md:209-214`, `transport.py:349-364`). Bonjour often gives no answer for 5-20 s | ID does NOT browse mDNS. Tidy needs its own mDNS client `[inf]` |
| D. Pair-verify | pymobiledevice3 | `RpPairingSocket::new(tcp)`, `RemotePairingClient::new(socket, host)`, `.connect(&mut file, pin_cb)`. It runs pair-verify and silently falls back to a full pair-setup if verification fails (ID `remote_pairing/mod.rs:109-121`) |
| E. Open the tunnel | `UserspaceRsdTunnel` (IS `transport.py:415-417`, `CONTRIBUTING.md:215-219`) | `create_tcp_listener()` returns a port (ID `remote_pairing/mod.rs:838-857`); TCP to that port; `connect_tls_psk_tunnel_native(stream, rpc.encryption_key())` (TLS 1.2 PSK + `CDTunnel` handshake) returning `CdTunnel{info: client_address, server_address, mtu, server_rsd_port}` (ID `remote_pairing/tunnel.rs:1-186`) |
| F. IPv6 stack in process | | `tcp::adapter::Adapter::new(Box::new(tunnel.into_inner()), client_ip, server_ip)`, `set_mss(min(mtu, 8192) - 60)`, `.to_async_handle()` (feature `tunnel_tcp_stack`, jktcp) (ID `ffi/src/tunnel_provider.rs:34-68`, `tcp/mod.rs`) |
| G. RSD handshake | | `adapter.connect(server_rsd_port)` then `RsdHandshake::new(stream)` (ID `services/rsd.rs:37-52`) |
| H. Open SpringBoard | | `SpringBoardServicesClient::connect_rsd(&mut adapter, &mut handshake)` (ID `lib.rs:153-168`; `services/rsd.rs:196-205`) which does `rsd_checkin` (ID `lib.rs:313-355`) |

Features: `remote_pairing`, `rsd`, `tunnel_tcp_stack`, `xpc`, `springboardservices`, `tcp` (ID `Cargo.toml:214-259`). `[code]`

Wi-Fi notes:

- Pairing file handling. IS relies on pymobiledevice3's `remote_<UDID>.plist` in `~/.local/share/pymobiledevice3/` (or `~/.pymobiledevice3/`). It holds the key that lets the computer talk to the phone, and IS never copies it (IS `docs/reference.md:297-300`). ID's `RpPairingFile` plist keys: `public_key` (data, 32 bytes), `private_key` (data, 32 bytes), `identifier` (string), `alt_irk` (optional data) (ID `remote_pairing/rp_pairing_file.rs`, `to_bytes`/`from_bytes`). Whether ID can read a pymobiledevice3 `remote_<UDID>.plist` is not verified. `[inf]` Tidy needs its own file, stored with owner-only access (it holds a private key).
- Records without the phone's `peer_alt_irk` (made by older pymobiledevice3) cannot be matched on the network (IS `CONTRIBUTING.md:204-208`). ID writes `alt_irk` after a successful `pair()` (ID `remote_pairing/mod.rs:372-376`). ID also exports `PeerDevice`, `compute_auth_tag` (ID `remote_pairing/mod.rs:34-38`); I did not read how they are meant to be used for matching.
- Only one userspace tunnel per process in pymobiledevice3 (IS `CONTRIBUTING.md:217-219`). Does `Adapter` allow more than one? Not checked. `[inf]`
- RSD handshake UUID. Since iOS 27.2 the phone remembers the handshake UUID of the last RSD peer on a tunnel. A connection that presents another UUID makes it close all the services it advertised, for every connection (ID `xpc/mod.rs:28-45`, `services/rsd.rs:43-44`). Use `default_handshake_uuid()` or call `set_default_handshake_uuid` once, before the first handshake, and use one per process. `[code]`
- A home screen write can close the whole tunnel (IS `device.py:162-178`). Reads after a write must be able to reopen the tunnel. `[dev]`
- Network needs: same network, phone awake and unlocked, mDNS (UDP 5353) allowed (IS `docs/reference.md:285-289,398-401`). On macOS, "Local Network" permission (RJ `README.md` "Connect your iPhone").

### 10.3 `idevice` API limits that matter here

| Limit | Detail | Source |
| --- | --- | --- |
| `get_apps` has no `ShowPlaceholders`/`ReturnAttributes` | It sends only `ApplicationType` and `BundleIDs` | ID `services/installation_proxy.rs:91-117` |
| `browse(options)` takes a raw plist `ClientOptions` | Could carry the options. Whether `Browse` honours `ShowPlaceholders` is not verified `[inf: open question 8]` | ID `installation_proxy.rs:369-400` |
| `Idevice::send_plist`/`read_plist` are private | Public: `send_raw`, `read_raw`, `get_socket(self)`. `InstallationProxyClient.idevice` and `SpringBoardServicesClient.idevice` are public fields | ID `lib.rs:245-270,363,574`, `installation_proxy.rs:37-40` |
| `set_icon_state` does not read a reply | Use a new connection for every read | ID `springboardservices.rs:185-193` |
| `get_icon_state(None)` omits `formatVersion` | Always pass `Some("2")` | ID `springboardservices.rs:123-133` |
| Read truncates dates | See 2.3 | ID `springboardservices.rs:145` |
| No `getHomeScreenWallpaperPNGData` | Only the preview call | ID `springboardservices.rs:244-296` |
| API churn | "Breaking changes will happen at each point release until 0.2.0. Pin to a specific version." | ID `README.md` "State" |
| `read_plist_value` allocates the device-sent u32 length | No cap | ID `lib.rs:611-621` `[inf]` |

---

## 11. iOS version differences

| Version | Behaviour | Source | Tag |
| --- | --- | --- | --- |
| iOS 17+ | Wi-Fi needs RemotePairing. Lockdown over TCP fails | IS `CONTRIBUTING.md:200-203`; IS `docs/reference.md:272` | `[dev]` |
| iOS 26 | Widgets, stacks and some apps carry an `iconLists` key, often empty | UJ `device.py:82-85` | `[dev]` |
| iOS 26 | Safari web apps ("Open as Web App") appear as `com.apple.mobilesafari` + own UUID `displayIdentifier` | IS `state.py:107-110` | `[dev]` |
| iOS 26.x | A write can close gaps on any page, including unchanged pages (iPhone 15 Pro; `formatVersion` omitted and 1-4 checked on 26.7.1) | IS `docs/reference.md:369-371`; RJ `gaps-notice.patch:1-9` | `[dev]` |
| iOS 26.5 sim | A single widget got a new id on every write; pins accepted | RJ `tests/test_widget_ids.py:1-8`; RJ `pinned-gaps.patch:8-11` | `[sim]` |
| iOS 26.6.2 | A web clip left out of a write is put in the first free spot on a page. A `com.apple.appleseed.FeedbackAssistant` stays in the App Library | HM `README.md`; HM `homescreen/device.py:178-183` | `[dev]` |
| iOS 26.4+ | Bonjour `_apple-mobdev2._tcp` carries `identifier` and `authTag` | ID `mdns.rs:1-12` | `[code]` |
| iOS 27.0 | `iconType: folder` is silently dropped on write, so write `listType: folder`. List form brings every omitted app back, stock apps included | UJ PR #4 body | `[dev]` |
| iOS 27.0.1 | Wallpaper request over Wi-Fi closed (`ConnectionTerminatedError`). `userSelectedElementIdentifier` dropped on write. Widget readback may lack `uniqueIdentifier` | IS `CONTRIBUTING.md:87-92`, `state.py:346-347`; RJ `tests/test_mcp_readback.py:1-8` | `[dev]` |
| iOS 27 | On a nearly full page SpringBoard may move a widget. It may put an unreported web clip into a freed slot. A web clip or web app left out is put back on a new last page | IS `state.py:393-401`, `CONTRIBUTING.md:220-223`, `CHANGELOG.md` 0.1.2 | `[dev]` |
| iOS 27.2 | 15-page limit. Helper apps (`AegirProxyApp`, `sidecar`) are dropped from a write. Hidden pages read as normal pages. Every RSD connection to a tunnel must present the same handshake UUID | IS `state.py:23-24`; IS `device.py:31-33`; IS `docs/reference.md:359-361`; ID `xpc/mod.rs:28-39` | `[dev]`/`[code]` |
| iOS 27.2 sim | List form imports as `{buttonBar, iconLists}` only; dictionary form honours `ignored`; `importIconState:` returns NO for the string form though it applies | HM `tools/sbhelper/README.md:27-41` | `[sim]` |
| iPadOS 26.6.2 | Grid 5 x 6 from metrics; tested with HM | HM `README.md` | `[dev]` |
| iOS 17, 18 | No evidence for the icon-state write. Unknown | | `[inf]` |

---

## 12. Pitfall catalogue

Each item says what breaks and where it comes from. IDs are stable so later phases can refer to them.

| ID | Pitfall | Source |
| --- | --- | --- |
| P1 | List-form `setIconState` re-adds every unlisted app (App Library, archived, stock) to the Home Screen | IS `CONTRIBUTING.md:162-164`; HM `README.md`; UJ PR #4 |
| P2 | `ignored` must hold EVERY installed User and System app not on screen. User-only is not enough | IS `CONTRIBUTING.md:165-167`; UJ PR #4 |
| P3 | `ignored` must include placeholders and offloaded apps. Lookup needs `ShowPlaceholders: true` | RJ `offloaded-apps.patch:1-10` |
| P4 | Recompute `ignored` at write time. Apps are installed and removed between read and write | IS `CONTRIBUTING.md:171-172` |
| P5 | `iconType: folder` folders vanish silently. Write `listType: folder` | IS `CONTRIBUTING.md:173-174`; UJ PR #4 |
| P6 | Reuse the read dictionaries. Do not rebuild widgets, web clips, web apps, offloaded apps | IS `CONTRIBUTING.md:175-178` |
| P7 | Keying by `bundleIdentifier` makes widgets of one extension and Safari web apps collide. Use `displayIdentifier` first | IS `CONTRIBUTING.md:179-182`, `state.py:145-158` |
| P8 | A web app is not Safari. Do not count `com.apple.mobilesafari` web apps as Safari on screen | IS `CONTRIBUTING.md:181-182`, `state.py:105-116` |
| P9 | Offloaded apps have no `bundleIdentifier`. Moving one home needs `{displayIdentifier}` | RJ `offloaded-apps.patch:55-64`; IS `model.py:127` |
| P10 | Web clips and web apps cannot be removed by a write. Omitting one makes iOS re-add it and the readback fails | IS `CONTRIBUTING.md:220-223`; HM `README.md` (workaround: send known web clips in `ignored`) |
| P11 | Hidden helper apps cannot be placed. SpringBoard drops them | IS `device.py:31-33`, `planner.py:232-243`; HM `homescreen/device.py:178-183` |
| P12 | Single configured widget: `uniqueIdentifier` is missing in the read. Without it in the write, settings are orphaned | HM `README.md`; RJ `widget-ids.patch:1-11` |
| P13 | Do not copy `userSelectedElementIdentifier` into `uniqueIdentifier` for a stack | RJ `widget-ids.patch:14-30`; RJ `tests/test_widget_ids.py:57-62` |
| P14 | `userSelectedElementIdentifier` is dropped by SpringBoard on a write. Exclude it from comparisons. A stack may reset its chosen widget | IS `state.py:346-347`; IS `docs/reference.md:366-368` |
| P15 | Maximum 15 pages. A layout with more is dropped by iOS, so refuse before writing | IS `state.py:23-24` |
| P16 | Dock max 4. Page max 24 cells. Widgets count 4/8/16. Placement is 2-D, so a linear count is necessary but not sufficient | IS `state.py:472-497`; RJ `pinned-gaps.patch:134-196` |
| P17 | Empty pages are not kept. Drop them before writing and compare without them | IS `docs/reference.md:377-378`, `model.py:277-283` |
| P18 | Gaps are lost on every write unless pins are sent. A read never shows them | HM `README.md`; RJ `gaps-notice.patch` |
| P19 | A pinned page must be written in screen order, or readback fails | RJ `pinned-gaps.patch:1-11,232-258` |
| P20 | Hidden pages read as normal and become visible after a write | IS `docs/reference.md:359-361` |
| P21 | SpringBoard often sends no reply to `setIconState`. pymobiledevice3 would wait forever. A reply proves nothing | IS `CONTRIBUTING.md:183-190` |
| P22 | `idevice` `set_icon_state` does not read a reply. A late reply may confuse a reused connection. Use a new connection per command | ID `springboardservices.rs:185-193`; `[inf]` for the late-reply risk |
| P23 | A write can drop the whole Wi-Fi tunnel. Re-open it, pin the UDID, then verify | IS `device.py:162-178`; RJ `wifi-reconnect.patch:1-5` |
| P24 | Verification needs retries. SpringBoard may be slow, especially over Wi-Fi (default 6 x 3 s) | IS `workflow.py:53-58`, `docs/reference.md:416-417` |
| P25 | iOS may reflow widgets on a nearly full page and may add unreported web clips. Accept both with a warning, fail on anything else | IS `state.py:393-429` |
| P26 | Do not require a configured widget's `uniqueIdentifier` in a read. It may be absent after the write. Two different ids still fail | RJ `widget-ids.patch:46-116` |
| P27 | Only one writer at a time, across processes | IS `workflow.py:133-168` |
| P28 | Apply and Restore must go only to the phone the layout or backup came from. Fail closed if either UDID is unknown | RJ `device-identity.patch` |
| P29 | A layout plan's fingerprint is not tied to a device. Add the UDID | RJ `device-identity.patch:1-8` |
| P30 | Wi-Fi: RSD handshake UUID must be the same across connections to one tunnel (iOS 27.2) | ID `xpc/mod.rs:28-39` |
| P31 | Wi-Fi: `RemotePairingClient::connect` falls back to pair-setup on verify failure. That is a user-consent flow, not a reconnect | ID `remote_pairing/mod.rs:109-121` `[inf: consequence]` |
| P32 | Wi-Fi: Bonjour answers are slow or missing for seconds. Race a direct connect to the last address against browse | IS `CONTRIBUTING.md:209-214` |
| P33 | `idevice::get_icon_state` truncates dates. Backups made through it are not exact copies | ID `utils/plist.rs:1-51` |
| P34 | `idevice` `get_apps` lacks `ShowPlaceholders`. Use `browse` or a raw message | ID `installation_proxy.rs:91-117,369-400` `[inf]` |
| P35 | Folders have no id on the device. Name them in the model and match by name then contents | IS `model.py:110-123,232-262` |
| P36 | Folder with default name may lack `displayName` | HM `homescreen/device.py:52-57` |
| P37 | An item with `elementType` set but not `widget` (for example `appPredictions`) may be mis-sized as 1 cell | IDB `SpringboardIconLayout.swift:212-219`; `[inf]` |
| P38 | `iconLists` key does not mean folder (widgets carry it) | UJ `device.py:79-95` |
| P39 | Keep read snapshots and backups as plist (dates, bytes). JSON loses them | IS `snapshots.py:1-5` |
| P40 | Never commit real phone data as fixtures | IS `CONTRIBUTING.md:148-149` |

---

## 13. Recommended Rust data model sketch (types only)

Design aims: lossless round trip, impossible to build the unsafe payload, unknown data kept and movable.

```rust
// ---- identity ---------------------------------------------------------------
pub struct Udid(String);
pub struct BundleId(String);          // CFBundleIdentifier
pub struct DisplayId(String);         // item identity key (displayIdentifier, else bundleIdentifier)

pub struct DeviceIdentity {
    pub udid: Option<Udid>,            // None means "unknown": block writes
    pub name: Option<String>,
    pub model: Option<String>,         // marketing name or ProductType
    pub ios_version: Option<String>,
    pub transport: TransportKind,      // Usb | Wifi
}

// ---- lossless plist ---------------------------------------------------------
/// A plist value that keeps Date, Data, Integer vs Real, Bool. No JSON.
pub struct PlistValue(/* wraps plist::Value */);
pub struct RawDict(/* wraps plist::Dictionary; all keys, even unknown */);

// ---- grid and limits --------------------------------------------------------
pub struct Grid {
    pub cols: u8, pub rows: u8,        // iPhone default 4 x 6
    pub dock_slots: u8,                // iPhone default 4
    pub folder_page_slots: u8,         // HM assumes 9; unverified
    pub max_pages: u8,                 // 15 (iOS 27.2 observation)
    pub source: GridSource,            // Default | DeviceMetrics(RawDict)
}

pub enum GridSize { Small, Medium, Large, ExtraLarge, Other(String) }  // Other => refuse write

// ---- items ------------------------------------------------------------------
/// Every variant keeps `raw`. Edits touch only list position, plus the named exceptions.
pub enum Item {
    App(AppItem),
    Offloaded(OffloadedItem),          // no bundleIdentifier
    WebClip(WebClipItem),
    WebApp(WebAppItem),                // includes "extra icon"
    Widget(WidgetItem),                // single or stack
    Folder(FolderItem),
    Opaque(OpaqueItem),                // unknown shape: movable, never edited
}

pub struct AppItem       { pub id: DisplayId, pub bundle: BundleId, pub raw: RawDict }
pub struct OffloadedItem { pub id: DisplayId, pub raw: RawDict }
pub struct WebClipItem   { pub id: DisplayId, pub url: String, pub raw: RawDict }
pub struct WebAppItem    { pub id: DisplayId, pub owner: BundleId, pub is_safari: bool, pub raw: RawDict }
pub struct OpaqueItem    { pub id: Option<DisplayId>, pub cells: Cells, pub raw: RawDict }

pub struct WidgetItem {
    pub id: DisplayId,                 // displayIdentifier
    pub size: GridSize,
    pub body: WidgetBody,
    pub raw: RawDict,
}
pub enum WidgetBody {
    Single { unique_id: Option<String>, selected_id: Option<String> },
    Stack  { elements: Vec<WidgetElement>, selected_id: Option<String> },
}
pub struct WidgetElement { pub unique_id: Option<String>, pub extension: Option<BundleId>,
                           pub container: Option<BundleId>, pub widget_kind: Option<String>,
                           pub raw: RawDict }

pub struct FolderItem {
    pub key: FolderKey,                // local only; the device has no folder id
    pub name: Option<String>,          // None keeps defaultDisplayName behaviour
    pub pages: Vec<Vec<FolderChild>>,  // no empty pages, no folders, no widgets
    pub raw: RawDict,                  // incl. defaultDisplayName, legacy iconType
}
pub enum FolderChild { App(AppItem), Offloaded(OffloadedItem), WebClip(WebClipItem),
                       WebApp(WebAppItem), Opaque(OpaqueItem) }
pub struct FolderKey(u32);

// ---- layout -----------------------------------------------------------------
pub struct Layout {
    pub device: DeviceIdentity,
    pub grid: Grid,
    pub dock: Vec<Item>,               // no widgets
    pub pages: Vec<Page>,              // no empty pages
    pub provenance: Provenance,        // read time, format "2", fingerprint
}
pub struct Page { pub items: Vec<Item>, pub pins: Option<PagePins> }   // pins never come from a read
pub struct PagePins(Vec<(DisplayId, Cell)>);                            // Cell 0..cols*rows
pub struct Cell(u8);

pub struct Fingerprint([u8; 32]);      // SHA-256 of the canonical structure (section 8)

// ---- device inventory -------------------------------------------------------
pub enum AppType { User, System }
pub struct InstalledApp {
    pub bundle: BundleId, pub name: String, pub kind: AppType,
    pub hidden: bool,                  // SBAppTags contains "hidden", or known helper
    pub offloaded: bool,               // IsDemotedApp
    pub placeholder: bool,             // IsPlaceholder
}
pub struct Inventory(Vec<InstalledApp>);        // read with ShowPlaceholders = true

// ---- change list and plan ---------------------------------------------------
pub enum Change {
    Added { id: DisplayId, to: Place },
    Moved { id: DisplayId, from: Place, to: Place },
    Reordered { id: DisplayId, from: Place, to: Place },
    ToLibrary { id: DisplayId, from: Place },
    Removed { id: DisplayId, from: Place },            // widget only; web clips are refused
    FolderCreated { key: FolderKey, name: Option<String> },
    FolderRenamed { key: FolderKey, old: Option<String> },
    FolderDeleted { key: FolderKey },
    PagesChanged { before: u8, after: u8 },
    Pinned { id: DisplayId, cell: Cell },
    Unpinned { id: DisplayId },
}
pub enum Place { Dock(u8), Page { page: u8, index: u8 }, FolderPage { folder: FolderKey, page: u8, index: u8 } }

pub struct Plan {
    pub device: Udid,                  // bound to one phone
    pub source: Fingerprint,
    pub target: Layout,
    pub changes: Vec<Change>,
    pub removals_allowed: bool,
}

// ---- wire payload: only constructible through `build_write_payload` ---------
pub struct WritePayload {              // private fields
    button_bar: Vec<PlistValue>,
    icon_lists: Vec<Vec<PlistValue>>,
    ignored: Vec<BundleId>,            // sorted, no overlap with on-screen ids
    page_ids: Option<Vec<String>>,     // only with pins
    list_metadata: Option<PlistValue>, // only with pins; grid 4x6
}
pub enum PayloadError { UnsafeShape, TooManyPages(usize), PageOverCapacity { page: usize, used: u16 },
                        DockFull, UnknownWidgetSize(String), NotRemovable(DisplayId),
                        HiddenApp(DisplayId), UnknownDevice, Overlap(Vec<BundleId>),
                        PinsNeedScreenOrder, Other(String) }

// ---- backup and readback ----------------------------------------------------
pub struct Backup {
    pub format: BackupFormat,          // version 1
    pub created: Timestamp,
    pub device: DeviceIdentity,        // udid required to restore
    pub state: PlistValue,             // exactly what the phone sent
    pub pins: Option<Vec<PagePins>>,
}
pub enum Tolerance {
    WidgetsReflowed(Vec<DisplayId>),
    UnreportedWebClips(Vec<DisplayId>),
    SingleWidgetIdMissing(Vec<DisplayId>),
    PinsUnverified,
    StackSelectionIgnored,
}
pub enum Verdict { Match { tolerated: Vec<Tolerance> }, Mismatch(Vec<Diff>), Unreadable }
pub struct Diff { pub at: Place, pub expected: String, pub actual: String }

pub enum Outcome { Applied { unconfirmed: bool, tolerated: Vec<Tolerance> },
                   RolledBack { rollback_verified: bool },
                   RollbackFailed { backup: PathBuf } }

// ---- device boundary --------------------------------------------------------
pub trait IconStateDevice {            // each call opens its own service connection
    async fn identity(&self) -> Result<DeviceIdentity, DeviceError>;
    async fn read_layout(&self) -> Result<Layout, DeviceError>;                      // formatVersion "2"
    async fn read_inventory(&self) -> Result<Inventory, DeviceError>;                // ShowPlaceholders
    async fn read_metrics(&self) -> Result<Grid, DeviceError>;
    async fn send_icon_state(&self, p: &WritePayload) -> Result<SendResult, DeviceError>; // reply optional
}
pub enum SendResult { Replied, NoReply }
```

Notes for phase 3:

- `Layout` must be able to round-trip a read with no edit to a payload whose item dictionaries equal the read. That is a test to write first.
- `Opaque` is the safety valve for item shapes nobody has seen. It can move but never changes. A write that moves an `Opaque` item must still pass the readback.
- `IconStateDevice` implementations must not reuse a connection after a send (P22).

---

## 14. Source conflicts (decide before coding)

| # | Topic | A says | B says |
| --- | --- | --- | --- |
| C1 | Hidden apps in `ignored` | IS: include them (`CONTRIBUTING.md:168-170`) | HM: exclude hidden and "never on home screen" apps (`homescreen/device.py:288-299`) |
| C2 | Missing web clip | IS: cannot be removed; refuse the layout (`CONTRIBUTING.md:220-223`) | HM: send known web clips in `ignored` (`README.md`) |
| C3 | Item form in write | IS/RJ: dictionaries as read | HM: bundle-id strings for apps and web clips (`homescreen/device.py:69-77`) |
| C4 | Widget `iconLists` | IS/RJ: keep | HM: strip (`homescreen/device.py:92-100`) |
| C5 | Reply to `setIconState` | IS: often none | IDB: exactly 4 bytes expected (`SpringboardServicesClient.swift:108-119`) |
| C6 | `getWallpaperPreviewImage` | ID: "wallpaper preview" | IS: a screenshot with icons (`CONTRIBUTING.md:90-92`) |
| C7 | Added apps in readback | UJ: accept and report (`layout_engine.py` `ios_added_apps`) | IS: only widget reflow and web clips are tolerated |
| C8 | Item without `bundleIdentifier` | IS/RJ: offloaded app | UJ: "pinned icon", a web shortcut or App Clip |
| C9 | Page cap | IS: 15 (iOS 27.2) | No source for older iOS |

---

## 15. Open questions that need a real iPhone

Run with a test phone, on USB first, with backups taken.

1. What do `getIconState` replies look like for `formatVersion` omitted, `"1"`, `"3"`, `"4"`? Same list? Any extra top-level data (App Library, page ids, today)?
2. Does `setIconState` send a reply, and how many bytes? Does the write still land if the client closes the connection right after sending (as `idevice` `set_icon_state` allows)? How long until a read shows it, USB and Wi-Fi?
3. Does a date with fractional seconds in an XML plist break `setIconState`? Does `iconModDate` matter at all? Can a write omit `iconModDate` and `bundleVersion`?
4. App items as strings vs dictionaries (C3). Does a dictionary carrying read-only keys (`iconModDate`, `bundleVersion`) cause problems on iOS 26 and 27? Do strings lose anything?
5. Hidden apps in or out of `ignored` (C1). What happens in each case, on 26.x and 27.x?
6. Widget `iconLists` keep or strip (C4).
7. Web clips: does listing a web clip id in `ignored` remove it from the pages without a rollback (C2)? Which id is used (`displayIdentifier`)? Does it differ by iOS version?
8. Does Installation Proxy `Browse` accept `ShowPlaceholders` and `ReturnAttributes` the way `Lookup` does? If not, can we send a raw `Lookup` through `idevice` (`Idevice::get_socket` + `send_raw`) safely?
9. Real reply of `getHomeScreenIconMetrics` on an iPhone, with all keys. Does it include dock, folder size, and page limit?
10. Folder page capacity: is 9 enforced? What does SpringBoard do with 10 items in a folder page? Folder count per dock? Can the dock hold a folder?
11. Page limit of 15 on iOS 17 and 18. Does the write of 16 pages drop silently there too?
12. Wi-Fi with `idevice` only: end to end from a pairing created over USB (promptless) to a SpringBoard read on iOS 17, 18, 26, 27. Is a pymobiledevice3 `remote_<UDID>.plist` readable by `RpPairingFile::from_bytes`? How do we match the phone's `_remotepairing._tcp` advert (alt_irk)? Does `PeerDevice`/`compute_auth_tag` do that? What happens when pair-verify fails (does the phone show a prompt)?
13. Which exact lockdown key and domain turn on "Wi-Fi connections" (needed once, over USB)? Can `idevice` set it?
14. Are gaps readable from any other service (e.g. through RSD/CoreDevice)? Is there a service for page hiding?
15. Widget pins: which id does `fixedLocations` use for a widget, a folder, or a web clip? Do pins on a page that has a widget work?
16. A stack's `userSelectedElementIdentifier`: can any write keep it? Does the single-widget `uniqueIdentifier` trick work for all widgets, including intents with parameters?
17. What does an item with `elementType: "appPredictions"` (Siri Suggestions) look like on a real read, and does it keep its place on a write?
18. Which apps are "never on the home screen" on current iOS (HM's list, IS's two helpers)? Is there a rule from `SBAppTags` or `ApplicationType` instead of a list?
19. Does a write change page identity such that iCloud, Focus pages or Lock Screen links break? (Not covered by any source.)
20. Does iPhone Air / Pro Max / SE report the same 4 x 6 grid and dock of 4? (Only sources for iPhone 15, 15 Pro, 16 Pro, 17 Pro.)
21. Maximum message size and time for a large layout (many web clips with `iconData`).
22. Does `plist::Dictionary` keep key order of the read? If a byte-for-byte compare of dictionaries is wanted, does key order matter to SpringBoard? (It should not, `[inf]`.)

---

## 16. Top ten pitfalls (one line each)

1. P1/P2: A list-form or short-`ignored` write puts every unlisted app, even App Library and stock apps, back on the Home Screen; always send `{buttonBar, iconLists, ignored}` with `ignored` = all installed User+System apps not on screen.
2. P3: `ignored` must include offloaded and downloading apps, which Installation Proxy only lists with `ShowPlaceholders`.
3. P5: Folders written with `iconType: "folder"` vanish without an error; use `listType: "folder"`.
4. P21/P22: SpringBoard often never answers `setIconState` and `idevice` never reads a reply; success is only a fresh-connection re-read that matches.
5. P6/P12: Reuse the read dictionaries unchanged; a configured single widget needs `uniqueIdentifier` copied from `userSelectedElementIdentifier` or its settings are orphaned.
6. P10: Web clips and Safari web apps cannot be removed by a write; omitting one makes the readback fail and forces a rollback.
7. P18/P19: Gaps are invisible on read and every write closes them unless pins are sent, in screen order.
8. P23: A write can drop the whole Wi-Fi tunnel; reopen it, pin the same UDID, then verify.
9. P28/P29: Write only to the phone the plan or backup came from, fail closed on an unknown UDID; a layout fingerprint alone does not identify a phone.
10. P15/P16/P30: Hard limits (15 pages, 24 cells, dock 4) must be refused before sending, and every Wi-Fi RSD connection on iOS 27.2 must use the same handshake UUID.
