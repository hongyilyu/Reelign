# Reelign merge policy

Run `/review-loop` before every merge, including squash merges. Never use Neon.
For runnable changes, an independent non-author must also build and verify the
app locally in an isolated checkout with temporary data.

Keep an external record of the review base, final reviewed commit and tree,
each verdict, verification evidence and how each blocker was resolved.
Hold the merge if any required approval, check or verification is missing or
any blocker remains open. The proposed merge tree must match the reviewed
tree. Review and verify any change again, including documentation, conflict
resolutions and changes introduced while squashing.

# Working in this repository

- On Linux, run `dev/warm-build` once in a new checkout, before the first cargo
  command. It copies compiled dependencies instead of building all 600 again.
  Keep checkouts on the disk that holds your home folder. On XFS and Btrfs the
  copy then takes almost no space.
- Never point two checkouts at the same `CARGO_TARGET_DIR`. Cargo can't tell
  them apart and may test the code of the other one without saying so.
- Test with `--workspace`, or select both `-p reelign-app -p reelign-ui`.
  `-p reelign-app` alone compiles about 130 dependencies a second time.
- Don't sleep for a fixed time to wait for something. Start slow commands in
  the background and let their end wake you.
- On GitHub, the Test workflow runs the default tests and the Build workflow
  runs none. Start the review and the app check without waiting for them.
