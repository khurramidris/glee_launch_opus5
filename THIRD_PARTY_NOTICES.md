# Third-party notices

Glee's own source code is licensed under the [MIT License](LICENSE). Glee
downloads and uses the following third-party components, which keep their own
licenses. License texts are included with the app under `legal/third-party/`.

| Component | Used for | License | Source |
| --- | --- | --- | --- |
| Gemma 4 E2B (QAT UD-Q4_K_XL GGUF) by Google DeepMind, GGUF conversion by Unsloth | Chat model, downloaded on first run | Apache-2.0 | <https://huggingface.co/unsloth/gemma-4-E2B-it-qat-GGUF> |
| BGE Small EN v1.5 (GGUF conversion by CompendiumLabs) | Memory search embeddings, downloaded on first run | MIT | <https://huggingface.co/CompendiumLabs/bge-small-en-v1.5-gguf> |
| llama.cpp (`v1.1.1` / `b12977`) | Local inference engine, downloaded on first run | MIT | <https://github.com/ggml-org/llama.cpp> |
| LLVM OpenMP runtime (`libomp140`, Windows engine only) | Parallel CPU inference | Apache-2.0 WITH LLVM-exception | <https://github.com/llvm/llvm-project> |
| sqlite-vec | Vector search inside SQLite (compiled into Glee) | MIT OR Apache-2.0 | <https://github.com/asg017/sqlite-vec> |
| SQLite | Local database (compiled into Glee) | Public domain | <https://sqlite.org> |
| Tauri | Desktop application framework | MIT OR Apache-2.0 | <https://tauri.app> |
| Microsoft Edge WebView2 (Windows) | Renders the interface | Microsoft software license | <https://developer.microsoft.com/microsoft-edge/webview2/> |
| React, Zustand, and other npm/Cargo dependencies | Application code | MIT, Apache-2.0, BSD, ISC, MPL-2.0 (e.g., `webpki-roots`), and compatible open-source licenses | See `package.json` and `src-tauri/Cargo.toml` |

The Gemma 4 E2B model is distributed by Google DeepMind (with QAT GGUF conversion
by Unsloth) under the Apache License 2.0; see the `LICENSE` and notice files in
its Hugging Face repository. When mirroring the model (for example via
`.github/workflows/mirror.yml`), retain its `LICENSE` and notice files alongside
the mirrored files per Apache-2.0 §4.
