---
name: fix
description: Fix a bug the user reported or a test found. Use whenever something "does not work", "still" does not work, or worked before.
---
1. Repeat in one sentence what the user saw and what they expected. Search the tests and `git log` for it: was it fixed or decided before?
2. Get evidence: a failing test, a log or a recording, in the state and on the device of the report. Without it, add logging, say so, and stop guessing.
3. Turn it into a test that fails for this reason.
4. Name the cause, then fix it with the smallest change.
5. In which other phases and modes (normal, barge-in, party, demo) can the same happen? Test and fix those too. If an order of inputs caused it, let `conversation/properties.rs` generate that order.
6. Run `./check.sh`. Report: cause, what changed, which test holds it now. If it had been green before, say why the tests missed it.
