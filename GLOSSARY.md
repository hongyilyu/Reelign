# Reelign glossary

[Product scope](README.md) · [Decisions](DECISIONS.md) · [Engineering plan](DESIGN.md)

The library tracks how well existing subtitles fit a particular recording. These terms separate the title people browse from the files and timing evidence the application checks.

## Library

### Library root

A folder the user chooses, including a mounted network share. A server can describe the same files under a different path.

### Item

One movie or one episode. A season or series groups episodes and counts each episode once.

### Film series

Films that belong together by folder or title. Each film keeps its own timing and its own decision.

### Decision

One answer the user gives. It covers one problem of one title, or the same problem across episodes of a season.

### Edition

A specific video file for an item. Two files can represent the same cut and still need separate timing checks.

### Reference

The timing evidence for an edition and selected audio track: where in the video a voice starts and stops.

### Transcript

The words recognized in an edition’s audio, split into phrases with their start times. It is evidence for timing, not a subtitle.

## Subtitles

### Target

One desired output track. A target can allow several alternatives in preference order, while two targets request two independent tracks.

### Bilingual subtitle

One track containing dialogue in two languages. Two independently selectable tracks are separate targets.

### Candidate

An existing subtitle under consideration for a target, with its original contents and source recorded.

### Plex listing

An offer returned by Plex on-demand search. It identifies a possible subtitle without supplying the text and timestamps required for a candidate.

### Cue

A timed subtitle entry with a start, an end and text. A cue may contain several lines.

### Timing map

A rule that converts a candidate's cue times to the edition's timeline. If parts of the candidate need different shifts, or after AI timing, every cue has a time of its own instead.

### Sidecar

A subtitle file stored alongside its video. An embedded track lives inside the video file.

## Decisions

### Check

An assessment of one edition and one target against the selected reference. A result applies only while its inputs and rules remain current.

### AI timing

An optional second attempt at a target whose check found candidates but no timing. It matches cues to the phrases of the transcript.

### Match

The phrase in which a cue starts. Matches from the language model become times only if enough of them agree.

### Gap

A part of a check that failed for one target, such as an unreadable file, an unfinished search or an AI timing attempt that failed. Without another candidate, the target could not be checked.

### Review

A decision reserved for a person because the proposed match, correction or destination is uncertain. While AI timing is on, it tries uncertain timing first.

### Publication

A verified write of a specific subtitle to its destination. A completed check can require review or find no match without publishing anything.
