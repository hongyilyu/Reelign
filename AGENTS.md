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
