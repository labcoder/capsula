# Third-party source notices

## NativeShell (development shell)

The unshipped `kumochi-shell-nsh` links [NativeShell v0.8.0](https://github.com/longbridge/nsh/tree/v0.8.0)
under [Apache-2.0](https://github.com/longbridge/nsh/blob/v0.8.0/LICENSE-APACHE). Its layout dependency
[Taffy 0.16.1](https://crates.io/crates/taffy/0.16.1) is available under MIT.
No NativeShell code is vendored, and its optional updater isn't linked.

## CLDR number spell-out data

The `intl` dependency embeds rule-based number formatting data from
[Unicode CLDR 48](https://github.com/unicode-org/cldr/tree/release-48).

UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 2004-2025 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.

SPDX-License-Identifier: Unicode-3.0

## Pele flowchart parser

The bounded flowchart parser in `crates/scene/src/mermaid/` is adapted from
[Pele](https://github.com/obsidianmd/pele), revision
`3a2f075ee0c3d914f0fad3545fc0f193693975ac` (1.13.0),
`src/diagrams/flowchart/`. No renderer, icons or other assets are included.

MIT License

Copyright (c) 2026 kepano

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## Mermaid-derived regression inputs

The input in `crates/scene/src/mermaid/read.rs`'s
`a_trailing_hyphen_belongs_to_the_id_before_an_odd_shape` test is reduced from
Pele's `tests/compat/flowchart/flow-text.spec.js:374` (the odd vertex whose id
ends in a minus). Pele records that input's source as
[Mermaid](https://github.com/mermaid-js/mermaid), version 12.1.0,
revision `21f72f07ea`.

In `crates/scene/src/mermaid/parse.rs`,
`bare_membership_mentions_reference_prior_explicit_nodes` combines the inputs
from `subgraph.spec.js:78` (the numeric-leading group id) and
`subgraph.spec.js:115` (the old-style group title). The class-suffix row in
`invalid_and_refused_sources_keep_their_codes` is minimized from
`flow-style.spec.js:181` (a class applied directly to a vertex). These are
regression strings embedded in the Rust tests, not vendored upstream suites.

`crates/scene/tests/mermaid.rs` reuses those inputs in
`unsupported_odd_shapes_after_a_trailing_hyphen_are_not_bad_arrows`,
`bare_membership_mentions_do_not_redeclare_a_shaped_node`,
`style_inside_an_unquoted_group_title_is_plain_text`, and
`a_class_suffix_after_a_shape_is_a_typed_refusal`. The five gate `.mmd` files
and `refused.json` are project-authored.

No upstream fixture directory or fixture inventory is vendored. The separate
offline compatibility audit is not shipped and is not a claim of full compatibility.

The MIT License (MIT)

Copyright (c) 2014 - 2022 Knut Sveidqvist

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.

## gpui-pre-windows 0.3.10 (`vendor/gpui-pre-windows/`)

- Upstream: Zed's `gpui_windows` crate (github.com/zed-industries/zed, `crates/gpui_windows`),
  published to crates.io as `gpui-pre-windows` 0.3.10, a snapshot of zed@08cbb88.
- License: Apache-2.0. The full text is in `vendor/gpui-pre-windows/LICENSE-APACHE`.
- Changes: Kumochi patches demand-driven frame wakes, hidden-window sizing, fast successful vsync
  waits, and primary work-area snapshots. Each modified file says so in its first line; the changes
  are described in [docs/development/gpui-patch.md](docs/development/gpui-patch.md).

## gpui-pre-macos 0.3.10 (`vendor/gpui-pre-macos/`)

- Upstream: Zed's `gpui_macos` crate (github.com/zed-industries/zed, `crates/gpui_macos`),
  published as `gpui-pre-macos` 0.3.10, snapshot `08cbb88a152c3751a43e853425a70e9f631a5918`.
- License: Apache-2.0; unchanged text at `vendor/gpui-pre-macos/LICENSE-APACHE`.
  Copyright/source notices are preserved; the published package supplied no NOTICE file.
- Changes: an opt-in GPUI-owned termination delegate and reply token. `src/platform.rs`
  and `src/gpui_macos.rs` are marked modified; `src/platform/termination.rs` and its tests
  are added under Apache-2.0. No renderer/core/Kit change or caller activation.
  Provenance, re-vendoring and limits: [docs/development/gpui-patch.md](docs/development/gpui-patch.md).

## Retained wrapped-label painting

`crates/shell/src/presence/overlay.rs` adapts the glyph traversal, aligned row origins and
paint bounds from `gpui-pre` 0.3.10's `src/text_system/line.rs` (Zed GPUI,
https://github.com/zed-industries/zed), licensed Apache-2.0. The adaptation uses its public
layout/glyph APIs with one current color and no underline, strikethrough or background runs;
hard lines continue to use GPUI's public layout painter. No dependency source is modified.
The full Apache-2.0 license is included at `vendor/gpui-pre-windows/LICENSE-APACHE`.

## ptts 0.6.0 (`vendor/ptts/`)

- Upstream: [gradium-ai/xn-ptts](https://github.com/gradium-ai/xn-ptts), the crates.io
  `ptts` 0.6.0 package (SHA-256 `2b158aa0dc7770331c6b6efa64d292e28ff95952a042977fa9262390a2b9a824`).
- License: MIT OR Apache-2.0. Both full license texts are retained in `vendor/ptts/`.
- Changes: `src/synth.rs` uses fallible stream-worker creation and the existing stream
  cleanup to close and join a partially started pipeline. Focused startup regressions are
  included there. An empty workspace boundary supports standalone package tests, using the
  unchanged `Cargo.lock` from the published package. No model weights or native audio runtime
  are vendored.

## wgpu-core 29.0.4 (`vendor/wgpu-core/`)

- Upstream: [gfx-rs/wgpu](https://github.com/gfx-rs/wgpu), the crates.io `wgpu-core` 29.0.4
  package (SHA-256 `2f519832254e56965a9940c4af57dcb75f702b6f6fa4a0b172f685395843a4d7`), a
  snapshot of wgpu@e99f5305ded96ff7006f0714d043a7f735bd45c2.
- License: MIT OR Apache-2.0. Both full license texts are retained in `vendor/wgpu-core/`.
- Changes: a device lost when the queue's pending writes begin recording is reported as lost
  instead of panicking. `src/device/queue.rs` and `src/resource.rs` say so in their first line;
  the whole change is `vendor/wgpu-core/patch.diff`, described in
  [docs/development/render.md](docs/development/render.md).

## Voice models (downloaded on request, not in the repo)

Kumochi downloads these only when the user installs voice. Pins and provenance are in
[docs/development/voice.md](docs/development/voice.md).

- **Parakeet TDT 0.6B v3** by NVIDIA, licensed under
  [CC-BY-4.0](https://creativecommons.org/licenses/by/4.0/), from
  [nvidia/parakeet-tdt-0.6b-v3](https://huggingface.co/nvidia/parakeet-tdt-0.6b-v3). Kumochi
  uses the int8 ONNX export by the sherpa-onnx project
  (`csukuangfj/sherpa-onnx-nemo-parakeet-tdt-0.6b-v3-int8`), which quantizes and converts the
  weights.
- **Phonon 31M English** and the **Juniper** voice by Gradium, licensed under Apache-2.0, from
  [gradium/phonon-31m-en](https://huggingface.co/gradium/phonon-31m-en) and
  [gradium/phonon-voices](https://huggingface.co/gradium/phonon-voices).
- **LFM3-Audio 2B** by Liquid AI (`Q4_K_M` weights and the `Q8_0` audio projector), licensed under
  the LFM Open License v1.0, from
  [LiquidAI/LFM3-Audio-2B-GGUF](https://huggingface.co/LiquidAI/LFM3-Audio-2B-GGUF). Section 5
  limits Commercial Use: it's licensed only while the user's Legal Entity stays under annual
  revenue of 10 million US dollars, and qualified non-profits are exempt for non-commercial or
  research purposes. Nothing offers this part yet.

## Voice native runtime (shipped beside `kumochid.exe`)

- **sherpa-onnx** 2.0.1 (`sherpa-onnx-c-api.dll`), Apache-2.0, from
  [k2-fsa/sherpa-onnx](https://github.com/k2-fsa/sherpa-onnx). It includes kaldi-native-fbank,
  kaldi-decoder, kaldifst, OpenFst and simple-sentencepiece, each Apache-2.0.
- **ONNX Runtime** 1.28.2 (`onnxruntime.dll`), MIT, from
  [microsoft/onnxruntime](https://github.com/microsoft/onnxruntime). It includes protobuf, re2,
  abseil, flatbuffers, cpuinfo, ONNX, Eigen (MPL-2.0; source at
  [gitlab.com/libeigen/eigen](https://gitlab.com/libeigen/eigen)) and Boost (BSL-1.0), among the
  components its `ThirdPartyNotices.txt` lists. This is a summary: that file and the other upstream
  license and NOTICE texts ship beside the DLLs.

## Voice GPU runtime (downloaded on request, not in the repo)

The GPU voice part extracts these from llama.cpp's pinned b12774 Windows Vulkan archive, only when
the user installs it:

- **llama.cpp** and **ggml** (`mtmd.dll`, `llama.dll`, `ggml.dll`, `ggml-base.dll`,
  `ggml-vulkan.dll` and the fourteen `ggml-cpu-*.dll`), MIT, from
  [ggml-org/llama.cpp](https://github.com/ggml-org/llama.cpp/tree/b12774), under its
  [LICENSE](https://github.com/ggml-org/llama.cpp/blob/b12774/LICENSE) at tag b12774.
- **LLVM OpenMP** (`libomp.dll`), Apache-2.0 WITH LLVM-exception, under the archive's
  `LICENSE-LLVM-OpenMP`.

The audit behind both lists is in [docs/development/voice-natives.md](docs/development/voice-natives.md).

## Unicode text validation ranges

The ranges used by `crates/brain/src/dispatch/draft_issue.rs` and `crates/scene/src/screen.rs` derive
from Unicode Character Database 17.0.0's
[`DerivedCoreProperties.txt`](https://www.unicode.org/Public/17.0.0/ucd/DerivedCoreProperties.txt),
[`DerivedGeneralCategory.txt`](https://www.unicode.org/Public/17.0.0/ucd/extracted/DerivedGeneralCategory.txt)
and [`PropList.txt`](https://www.unicode.org/Public/17.0.0/ucd/PropList.txt).
The merged range check is project code; no Unicode data file or runtime library is vendored.

UNICODE LICENSE V3

COPYRIGHT AND PERMISSION NOTICE

Copyright © 1991-2026 Unicode, Inc.

NOTICE TO USER: Carefully read the following legal agreement. BY
DOWNLOADING, INSTALLING, COPYING OR OTHERWISE USING DATA FILES, AND/OR
SOFTWARE, YOU UNEQUIVOCALLY ACCEPT, AND AGREE TO BE BOUND BY, ALL OF THE
TERMS AND CONDITIONS OF THIS AGREEMENT. IF YOU DO NOT AGREE, DO NOT
DOWNLOAD, INSTALL, COPY, DISTRIBUTE OR USE THE DATA FILES OR SOFTWARE.

Permission is hereby granted, free of charge, to any person obtaining a
copy of data files and any associated documentation (the "Data Files") or
software and any associated documentation (the "Software") to deal in the
Data Files or Software without restriction, including without limitation
the rights to use, copy, modify, merge, publish, distribute, and/or sell
copies of the Data Files or Software, and to permit persons to whom the
Data Files or Software are furnished to do so, provided that either (a)
this copyright and permission notice appear with all copies of the Data
Files or Software, or (b) this copyright and permission notice appear in
associated Documentation.

THE DATA FILES AND SOFTWARE ARE PROVIDED "AS IS", WITHOUT WARRANTY OF ANY
KIND, EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT OF
THIRD PARTY RIGHTS.

IN NO EVENT SHALL THE COPYRIGHT HOLDER OR HOLDERS INCLUDED IN THIS NOTICE
BE LIABLE FOR ANY CLAIM, OR ANY SPECIAL INDIRECT OR CONSEQUENTIAL DAMAGES,
OR ANY DAMAGES WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS,
WHETHER IN AN ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION,
ARISING OUT OF OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THE DATA
FILES OR SOFTWARE.

Except as contained in this notice, the name of a copyright holder shall
not be used in advertising or otherwise to promote the sale, use or other
dealings in these Data Files or Software without prior written
authorization of the copyright holder.
