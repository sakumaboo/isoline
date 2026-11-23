# Test images

Tiny textures for the `image()` tests (#70). Both tile, and both were baked
by isoline itself from the graphs next to them, on the CPU:

- `tile.png`: 32×32 sRGB colour, `isoline build tile.isoline --size 32 --format png`
  (then renamed from `tile_albedo.png`).
- `height.exr`: 24×16 `f32` greyscale with values outside [0, 1],
  `isoline build height.isoline --size 24x16 --format exr --bits 32` (from
  `height_height.exr`). It is not square on purpose.
- `mask.png`: 48×48 8-bit greyscale, a tileable mask of hard shapes for
  texture-to-SDF (`distance_transform(image("mask.png").r)`, #77),
  `isoline build mask.isoline --size 48 --format png --bits 8` (from
  `mask_mask.png`).
