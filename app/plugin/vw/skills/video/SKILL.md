---
name: video
description: Vibe Work's video_frames tool - review video frames at given seconds, with even spacing, at an interval or at scene changes, as single frames or contact sheets.
---

`video_frames` is on `mcp_vw` inside `run_typescript`; one program has 60 s for all of its tool calls:

```ts
const frames = await tools.mcp_vw.video_frames({"path":"clips/demo.mp4","selection":{"kind":"timestamps","times_ms":[1000,3500]},"output":"contact_sheet","max_edge":960});
const sheet = await tools.mcp_vw.video_frames({"path":"clips/demo.mp4","selection":{"kind":"uniform","start_ms":0,"end_ms":60000,"count":6},"output":"contact_sheet"});
```

Windows, macOS and Linux (Linux uses the media support installed on the computer; if the tool is not listed, ask for stills). The source is a regular local file up to 512 MiB and two hours long. Audio is not processed.

- Times are integer milliseconds. `timestamps` selects `times_ms`; `uniform` selects `count` evenly spaced frames; `interval` also needs `every_ms` and `max_frames`; `scene_changes` compares small pictures at `step_ms`, with `max_frames` and at most 240 samples.
- Every range selection (all but `timestamps`) needs `start_ms` and exclusive `end_ms` within the video. One selection spans at most ten minutes and returns at most 24 frames. Scene changes return the earliest cuts and report sampled coverage and omitted cuts; subtle cuts or events between samples can be missed.
- `output` is `frame` (one selected frame), `contact_sheet` (one image of the selected frames) or `metadata` (no image). `max_edge` is 64..1280 pixels. Images share the turn's image allowance.
- The result reports requested and actual times and the planned frame and image counts. Unsupported formats, worker failures and limits have separate outcomes.
