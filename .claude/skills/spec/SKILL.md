---
name: spec
description: Plan a new module or a larger feature before any code. Use when a wish adds a module or changes the core workflow.
---
Result: `docs/SPEC.md`, one page for this feature, approved by the user. It fits `ARCHITECTURE.md` or says what changes there. No code before that.

1. Search for 3 to 5 existing apps and what their users ask for. Look into the existing modules and mq-bridge for parts to take over.
2. Ask at most four questions, only those whose answer changes the plan. Suggest an answer to each.
3. Write the page:
   - **For whom and when**: one sentence.
   - **Core workflow**: at most 5 steps, each what the user does and what they then see or hear.
   - **Version 1**: what these steps need, nothing else.
   - **Not in version 1**: every other wish, with one line on why. Nothing is dropped silently.
   - **Messages**: every message the feature adds or changes, with sender and receiver, and what happens in each phase of a turn. It becomes the test.
   - **Risks**: what may not work at all, and the probe with a number that decides it.
   - **Devices**: the oldest and the usual one it has to run on.
4. Build in this order: probes of the risks; the core workflow, bare, on the real device; tests without models or devices, `check.sh` and CI; only then features, one by one.
