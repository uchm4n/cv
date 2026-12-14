# Icons

All icon assets derive from the site favicon artwork
(`public/favicon.svg` — red rounded square with a white CV document).

## Tray icons

- **`tray-32.rgba`** — the favicon (`public/favicon.ico`, 32×32 entry)
  decoded to raw 32×32 RGBA, in full color. Used for the system tray on
  Windows and Linux (`src/standalone/tray.rs`).
- **`tray-mac-template.svg` → `tray-mac-64.rgba`** — macOS menu-bar
  template glyph: the same document mark redrawn as a monochrome cutout
  (opaque document, transparent person and lines). macOS draws template
  images from the alpha channel only and recolors them automatically for
  the light or dark menu bar, so it is handed to `with_icon_templated`
  on macOS only. 64×64 RGBA (16,384 bytes) keeps it crisp on Retina.

### Regenerate tray-32.rgba

Decode the 32×32 PNG entry of `public/favicon.ico` with Python 3
(standard library only) from the repo root:

```bash
python3 - <<'PY'
import struct, zlib
ico = open('public/favicon.ico','rb').read()
_,_,count = struct.unpack('<HHH', ico[:6])
png = None
for i in range(count):
    w,h,_,_,_,_,size,off = struct.unpack('<BBBBHHII', ico[6+i*16:6+(i+1)*16])
    if w == 32:
        png = ico[off:off+size]
assert png, 'no 32x32 entry'
pos = 8; idat = b''
width = height = None
while pos < len(png):
    ln = struct.unpack('>I', png[pos:pos+4])[0]; typ = png[pos+4:pos+8]
    if typ == b'IHDR':
        width, height, depth, ctype, *_ = struct.unpack('>IIBBBBB', png[pos+8:pos+8+13])
        assert (depth, ctype) == (8, 6), (depth, ctype)
    elif typ == b'IDAT':
        idat += png[pos+8:pos+8+ln]
    pos += 12 + ln
raw = zlib.decompress(idat)
stride = width * 4
out = bytearray(); prev = bytearray(stride); p = 0
for y in range(height):
    f = raw[p]; p += 1
    line = bytearray(raw[p:p+stride]); p += stride
    for x in range(stride):
        a = line[x-4] if x >= 4 else 0
        b = prev[x]
        c = prev[x-4] if x >= 4 else 0
        if f == 1: line[x] = (line[x] + a) & 0xff
        elif f == 2: line[x] = (line[x] + b) & 0xff
        elif f == 3: line[x] = (line[x] + (a + b)//2) & 0xff
        elif f == 4:
            pa = abs(b - c); pb = abs(a - c); pc = abs(a + b - 2*c)
            pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
            line[x] = (line[x] + pr) & 0xff
    out += line; prev = line
open('resources/icons/tray-32.rgba','wb').write(bytes(out))
print('wrote', len(out), 'bytes')
PY
```

### Regenerate tray-mac-64.rgba

Edit `resources/icons/tray-mac-template.svg` if needed, then render it
with `rsvg-convert` (`brew install librsvg`) and decode the 64×64 PNG to
raw RGBA (RGB forced to black; template images use alpha only):

```bash
rsvg-convert -w 64 -h 64 resources/icons/tray-mac-template.svg -o /tmp/tray-mac.png
python3 - <<'PY'
import struct, zlib
data = open('/tmp/tray-mac.png', 'rb').read()
pos = 8; idat = b''; w = h = 0
while pos < len(data):
    ln = struct.unpack('>I', data[pos:pos+4])[0]; typ = data[pos+4:pos+8]; body = data[pos+8:pos+8+ln]
    if typ == b'IHDR': w, h, depth, ctype, *_ = struct.unpack('>IIBBBBB', body)
    elif typ == b'IDAT': idat += body
    pos += 12 + ln
assert (w, h, depth, ctype) == (64, 64, 8, 6), (w, h, depth, ctype)
raw = zlib.decompress(idat); stride = w * 4; out = bytearray(); prev = bytearray(stride); p = 0
for y in range(h):
    f = raw[p]; p += 1; line = bytearray(raw[p:p+stride]); p += stride
    for x in range(stride):
        a = line[x-4] if x >= 4 else 0
        b = prev[x]
        c = prev[x-4] if x >= 4 else 0
        if f == 1: line[x] = (line[x] + a) & 0xff
        elif f == 2: line[x] = (line[x] + b) & 0xff
        elif f == 3: line[x] = (line[x] + (a + b)//2) & 0xff
        elif f == 4:
            pa = abs(b - c); pb = abs(a - c); pc = abs(a + b - 2*c)
            pr = a if (pa <= pb and pa <= pc) else (b if pb <= pc else c)
            line[x] = (line[x] + pr) & 0xff
    out += line; prev = line
for i in range(0, len(out), 4):
    out[i] = out[i+1] = out[i+2] = 0
open('resources/icons/tray-mac-64.rgba', 'wb').write(bytes(out))
print('wrote', len(out), 'bytes')
PY
```

## macOS app icon (`packaging/macos/CV.icns`)

The application bundle icon is the favicon artwork rendered at every
iconset size and packed with `iconutil` (macOS only, on the maintainer
machine):

```bash
T=$(mktemp -d)
mkdir "$T/CV.iconset"
for spec in "16 icon_16x16.png" "32 icon_16x16@2x.png" \
            "32 icon_32x32.png" "64 icon_32x32@2x.png" \
            "128 icon_128x128.png" "256 icon_128x128@2x.png" \
            "256 icon_256x256.png" "512 icon_256x256@2x.png" \
            "512 icon_512x512.png" "1024 icon_512x512@2x.png"; do
  set -- $spec
  rsvg-convert -w "$1" -h "$1" public/favicon.svg -o "$T/CV.iconset/$2"
done
iconutil -c icns "$T/CV.iconset" -o packaging/macos/CV.icns
rm -rf "$T"
```

`packaging/package.py` copies the file to `CV.app/Contents/Resources/`
and `packaging/macos/Info.plist` names it via `CFBundleIconFile = CV`.
To swap in a different mark entirely, replace `public/favicon.ico`
(keeping a 32×32 RGBA PNG entry) and regenerate the three assets;
no Rust code change is needed as long as the raw RGBA sizes stay
`tray-32.rgba` = 4,096 bytes (32×32×4) and `tray-mac-64.rgba` =
16,384 bytes (64×64×4).
