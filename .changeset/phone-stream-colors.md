---
default: patch
---

Phone pictures in the Viewer now show true colors. Before, a USB iPhone's picture looked oversaturated: its greens and reds came out too strong, because the stream was decoded with the wrong color matrix. Now each frame is decoded with the matrix it is tagged with.
