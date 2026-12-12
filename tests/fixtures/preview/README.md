# Synthetic camera and JPEG XL fixtures

All pixels are literal quadrants generated locally. These files are test inputs only.
Tests read the checked-in versions with no external tools.

| File | Source | Expected display, read left to right and top to bottom |
| --- | --- | --- |
| right.dng | 384×256 16-bit RGGB, orientation 6 | 256×384 blue, red, yellow, green from the sensor. The separate 192×128 JPEG gives 128×192 red, blue, green, yellow. The grey 48×32 TIFF thumbnail must never be the displayed photograph. |
| plain.jxl | 192×128 lossless naked RGB codestream | Red, green, blue, yellow, all opaque |
| alpha.jxl | 192×128 lossless RGBA container | The same colours with alpha 255, 192, 128, 0. Ignore RGB under zero alpha. |

To rebuild in a new directory, run `python3 generate.py /path/to/new-fixtures` from this folder.
The original encoders were libjpeg-turbo's `cjpeg`, Pillow 13.0.0 and pillow-jxl-plugin
1.3.8 on Python 3.12. Use `--dng-only` to rebuild just the RAW with cjpeg.
Encoder versions can change the byte stream. Compare dimensions, orientation and
colours at quadrant centres before replacing any fixtures.
