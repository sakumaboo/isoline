# isoline

A node-based, math-first SDF & procedural texture generator.

- Rust + wgpu + egui
- Graphs are text (diffable, scriptable); the node editor is a view of that text
- 100% headless CLI baking for CI and game build pipelines
- Tileable 2D/3D noise and SDF patterns
- PNG / EXR / KTX2 / DDS output with channel packing

Status: pre-alpha, design phase. See `docs/DESIGN.md` (in progress).
