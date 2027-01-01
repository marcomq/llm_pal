---
name: finish
description: Hand over finished work. Use when all open points of a session are done, before telling the user that something is ready.
---
1. Go through the user's messages of this session: is every point done, or named as open?
2. Read the diff once as a stranger: leftovers, texts without translation, a control without a test, documentation that is no longer true.
3. If the CodeRabbit CLI is there, run a local review now, not after the push. Check each finding against the code before acting on it.
4. `./check.sh full`, once. If something fails, fix it; only then again.
5. Look at the last CI run of the branch (`gh run list --branch <branch> --limit 1`). If it is red, find out why, unasked.
6. `./build.sh install` on the connected test devices. No device: say so, do not wait.
7. Report, short: what is new, what to try on the device (at most 3 things, with what should happen), what is open, what to commit.
