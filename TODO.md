# eternAI To Do

## Structured/queryable memory roadmap

### Phase 1 — DONE (commit 3dc9c61, 2026-12-10)
- Structured `remember` with category + tags:
  `- [YYYY-MM-DD HH:MM:SS] (model turn=X cat:Y tags:a,b) fact`
- Categories: user_preference, user_fact, relationship, project, event, pattern
- New `recall` tool on both tiers: filter by category, tag, text pattern,
  recency window; returns newest N facts oldest-first
- Tolerant line parser (`parse_memory_line`) handles legacy untagged lines
- Desktop rebuilt via Tauri CLI; APK 0.1.5 (versionCode 7) has the new .so

### Phone APK install (pending user action)
- adb is flaky; install manually:
  `apps\android\app\build\outputs\apk\debug\eternai-android-0.1.5-arm64-debug.apk`
- After install, sanity-check on device: ask eterna to `remember` a fact with
  a category, then `recall` it back.

### Feature: Proactive outreach — DONE, shipped in v0.1.6
- OutreachWorker: 30-min WorkManager wake + persisted random deadline
  -> greetings 2-4h apart; quiet hours 22:00-08:00; idle-only (4h)
- Wake bug fix (53d4d3f): Samsung Deep Idle deferred the wakes, so
  notifications only showed on app open. MainActivity now requests a
  battery-optimization exemption once (paired installs only) — accept
  the dialog, or set Settings > Apps > EternAI > Battery > Unrestricted
  manually if it never appears.
- Greeting-in-chat fix + configurable cadence (867a69d, 2026-12-11):
  greetings are recorded as real turns (assistant-only, engine
  "high_power"/model "outreach"); Settings > Proactive check-ins page
  with idle gate, min gap, and quiet-hours sliders.
- Diagnostics + forced test (67727fd, 2026-12-11): notify before turn
  recording (sync-mutex stall could swallow the notification), gate
  decision logging, "Test check-in now" button.
- Test mode (0171680, 2026-12-11): fires a check-in on every wake with
  gates skipped; user-verified working including the 30-min wake cycle.
- Outreach tools (34e2115, 2026-12-12): greetings may use `recall` and
  `generate_image` only; tool steps persist with the turn, user-tested.
- v0.1.6: Android versionCode 8; shipped 2026-12-13.

### Phase 2 — soft decay & ranking (DONE)
- Rank recall results by category importance + recency (no hard deletes):
  - Permanent categories (user_fact, relationship, user_preference) never decay
  - event/pattern/project fade in ranking, not in storage
- Surface "what changed recently?" style results in recall output
  (facts sorted by score instead of pure chronology)
- Deterministic policy only — no LLM-issued confidence scores
- Implementation: `memory_relevance_score` in crates/etern-core/src/tools.rs
  scores permanent categories a flat 2.0 and everything else
  `1.0 + 0.5^(age_days/14)` (14-day half-life); recall() returns facts
  best-score-first with ties broken newest-first, each fact carries a
  `score` field (published to 2 decimals). Legacy untagged lines decay
  like event/pattern/project. Tests: recall_ranks_by_soft_decay_and_keeps_old_facts,
  recall_fresh_facts_beat_equally_old_fading_ones. Desktop/Android binaries
  need a rebuild to pick this up (they statically link etern-core).

### Feature: Multiple chats/companions (in progress)
- User decisions: manage on both phone and desktop; duplicate = full copy;
  outreach/image-settings/edge-window per-companion; existing chat becomes
  the "default" companion (nothing deleted).
- NEW: outreach gets a master toggle, default OFF (worker skips wakes when
  off; forced test runs still work).
- Done: store schema (`companions` table, `turns.companion_id` column +
  backfill via DEFAULT 'default', companion CRUD methods,
  latest_conversation_turns_for_companion); gateway `/etern/companions`
  REST API (list/get/create/update/delete/duplicate, wired into router);
  Android CompanionRegistry (filesDir/companions.json, per-companion data
  dirs under companions/<id>/, default keeps legacy layout), companion
  manager bottom sheet (create/rename/delete; select switches active id),
  Prefs: activeCompanionId, per-companion personality, outreachEnabled
  toggle + worker gate + settings switch; gateway sync endpoints scoped by
  companion_id (push/window/turns/transcript/clear/personality; seq spaces
  per (device, companion); unknown companions auto-registered) with tests;
  phone switch-reload (EternApplication.loadCompanionFiles + switchCompanion
  under syncMutex, contextChange StateFlow, ChatViewModel re-collects and
  swaps personality/transcript); OutreachWorker reads the active companion's
  personality/memory/transcript; gateway duplicate now full-copies (turns
  re-inserted under the new companion_id with fresh ids; MEMORY.md copied via
  per-companion roots); gateway memory (read/write/sync/edit) is
  companion-scoped — default keeps the legacy `tool_root/memory/MEMORY.md`,
  others live at `tool_root/companions/<id>/memory/MEMORY.md`; phone memory
  sync + memory editor pass the active companion; companions API gained the
  auth checks it was missing; desktop Tauri companion UI (companion selector in
  the topbar, create/rename/duplicate/delete in Settings, per-companion
  personality cache, chat history + memory editor scoped to the active
  companion, chat_send records the companion on its turn); desktop
  remember/recall land in the companion's own memory file
  (`/etern/tools/execute` takes `companion_id`; `ToolRuntime::with_memory_root`
  re-anchors the memory backend while sharing the sandbox); gateway
  test-state tool_root is now a throwaway dir so companion-scoped tool memory
  stays disposable.
- Next: per-companion image settings (if wanted); rebuild binaries
  (cargo ndk arm64 .so + `npm run tauri build` in apps/desktop); release.

### Phase 3 — semantic/vector search (not started)
- Optional local embedding model for "find memories similar to this feeling"
- Must run on both tiers or stay server-side only; decide based on phone RAM
- Keep text recall as the always-available fallback

### Other open ideas (from earlier design discussion)
- Emotional/relational memory entries (emotion + resolution fields on events)
- Periodic consolidation via the journal routine (merge duplicates, promote facts)
- MEMORY.md stays the human-readable export; structured lines are the source
  of truth; sync by line-union (desktop <-> phone)