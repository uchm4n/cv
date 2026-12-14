# Tray icon

`tray-32.rgba` is the site favicon (`public/favicon.svg` /
`public/favicon.ico`, referenced from `resources/views/app.html`)
decoded from the 32×32 PNG entry of `public/favicon.ico` to raw
32×32 RGBA. `src/standalone/tray.rs` embeds it with `include_bytes!`
and hands it to `tray_icon::Icon::from_rgba` on every platform, in
full color (never macOS template-flattened).

## Regenerate / swap

When the favicon changes, regenerate the asset from the repo root
with Python 3 (standard library only):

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

To swap in a different mark entirely, replace `public/favicon.ico`
(keeping a 32×32 RGBA PNG entry) or regenerate `tray-32.rgba` from
any 32×32 RGBA source and commit the new asset; no code change is
needed. The asset must stay exactly 4096 bytes (32×32×4).
