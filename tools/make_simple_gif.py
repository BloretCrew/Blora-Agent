#!/usr/bin/env python3
"""生成一个简单的动画 GIF（纯标准库，无第三方依赖）。

用法: python3 tools/make_simple_gif.py [输出路径]
"""
import math
import struct
import sys

W, H = 480, 270
FRAMES = 36
FPS = 12
HORIZON = 170


def make_palette():
    """3-3-2 RGB 调色板，索引可直接由像素位移算出。"""
    pal = bytearray()
    for i in range(256):
        r = ((i >> 5) & 7) * 255 // 7
        g = ((i >> 2) & 7) * 255 // 7
        b = (i & 3) * 255 // 3
        pal += bytes((r, g, b))
    return bytes(pal)


def lzw_encode(indices, min_code_size=8):
    clear = 1 << min_code_size
    end = clear + 1
    code_size = min_code_size + 1
    next_code = end + 1
    table = {}
    out = bytearray()
    bitbuf = 0
    bitcount = 0

    def emit(code):
        nonlocal bitbuf, bitcount
        bitbuf |= code << bitcount
        bitcount += code_size
        while bitcount >= 8:
            out.append(bitbuf & 0xFF)
            bitbuf >>= 8
            bitcount -= 8

    emit(clear)
    prefix = indices[0]
    for k in indices[1:]:
        key = (prefix, k)
        nxt = table.get(key)
        if nxt is not None:
            prefix = nxt
            continue
        emit(prefix)
        if next_code < 4096:
            table[key] = next_code
            next_code += 1
            # 解码端比编码端晚一步建表，所以 code_size 要在 next_code 超过阈值后再加
            if next_code > (1 << code_size) and code_size < 12:
                code_size += 1
        else:
            emit(clear)
            table.clear()
            code_size = min_code_size + 1
            next_code = end + 1
        prefix = k
    emit(prefix)
    emit(end)
    if bitcount:
        out.append(bitbuf & 0xFF)
    return bytes(out)


def pack_subblocks(data):
    parts = bytearray()
    for i in range(0, len(data), 255):
        chunk = data[i:i + 255]
        parts.append(len(chunk))
        parts += chunk
    parts.append(0)
    return bytes(parts)


def idx_of(r, g, b):
    return ((r >> 5) << 5) | ((g >> 5) << 2) | (b >> 6)


def lerp(a, b, t):
    return a + (b - a) * t


def clamp(v):
    return 0 if v < 0 else 255 if v > 255 else int(v)


# 预计算静态背景（天空 + 海面）
SKY = []
for y in range(HORIZON):
    t = y / (HORIZON - 1)  # 0=顶部 1=地平线
    r = lerp(18, 255, t ** 1.6)
    g = lerp(20, 138, t ** 1.8)
    b = lerp(64, 52, t ** 1.2)
    SKY.append((clamp(r), clamp(g), clamp(b)))

SEA = []
for y in range(HORIZON, H):
    t = (y - HORIZON) / (H - HORIZON - 1)
    r = lerp(118, 12, t ** 0.7)
    g = lerp(58, 16, t ** 0.7)
    b = lerp(96, 58, t ** 0.6)
    SEA.append((clamp(r), clamp(g), clamp(b)))

# 星星: (x, y, 相位)
STARS = []
for i in range(46):
    x = (i * 97 + 13) % W
    y = (i * 53 + 7) % (HORIZON - 60)
    STARS.append((x, y, i * 0.7))

# 云: (初始x, y, 宽度, 高度, 速度, 颜色)
CLOUDS = [
    (40, 70, 90, 12, 0.8, (200, 120, 110)),
    (260, 100, 70, 9, 0.5, (220, 140, 100)),
    (150, 45, 60, 8, 0.35, (140, 110, 140)),
]

SUN_X, SUN_Y, SUN_R = 330, 150, 26


def render_frame(t):
    """t: 0..1 帧相位"""
    buf = bytearray(W * H)
    # 天空
    for y in range(HORIZON):
        c = SKY[y]
        base = idx_of(*c)
        row = y * W
        buf[row:row + W] = bytes((base,)) * W
    # 海面
    for y in range(HORIZON, H):
        c = SEA[y - HORIZON]
        base = idx_of(*c)
        row = y * W
        buf[row:row + W] = bytes((base,)) * W

    # 星星闪烁
    for sx, sy, ph in STARS:
        bright = 0.5 + 0.5 * math.sin(t * 2 * math.pi * 2 + ph)
        if bright > 0.35:
            r = int(180 + 75 * bright)
            g = int(180 + 60 * bright)
            b = int(200 + 40 * bright)
            buf[sy * W + sx] = idx_of(r, g, b)

    # 云（水平漂移 + 环绕）
    for cx0, cy, cw, ch, speed, (cr, cg, cb) in CLOUDS:
        cx = (cx0 + speed * t * W) % (W + cw * 2) - cw
        ci = idx_of(cr, cg, cb)
        for dy in range(-ch, ch + 1):
            yy = cy + dy
            if yy < 0 or yy >= HORIZON:
                continue
            half = cw * math.sqrt(max(0.0, 1 - (dy / (ch + 1)) ** 2))
            x0 = int(cx - half)
            x1 = int(cx + half)
            x0 = max(0, x0)
            x1 = min(W - 1, x1)
            if x1 >= x0:
                row = yy * W
                buf[row + x0:row + x1 + 1] = bytes((ci,)) * (x1 - x0 + 1)

    # 太阳与光晕
    for dy in range(-SUN_R * 2, SUN_R * 2 + 1):
        yy = SUN_Y + dy
        if yy < 0 or yy >= HORIZON:
            continue
        for dx in range(-SUN_R * 2, SUN_R * 2 + 1):
            xx = SUN_X + dx
            if xx < 0 or xx >= W:
                continue
            d = math.hypot(dx, dy)
            if d <= SUN_R:
                rr, gg, bb = 255, 245, 190
            elif d <= SUN_R + 10:
                k = 1 - (d - SUN_R) / 10
                rr, gg, bb = int(lerp(200, 255, k)), int(lerp(120, 200, k)), int(lerp(60, 110, k))
            else:
                continue
            buf[yy * W + xx] = idx_of(rr, gg, bb)

    # 海面波光（太阳倒影 + 普通波浪）
    for y in range(HORIZON, H):
        trow = (y - HORIZON) / (H - HORIZON - 1)
        for x in range(W):
            wave = math.sin(x * 0.045 + y * 0.35 + t * 2 * math.pi * 2)
            shimmer = math.sin(x * 0.12 - y * 0.6 + t * 2 * math.pi * 3)
            d_sun = abs(x - SUN_X) / (60 + 90 * trow)
            val = 0.0
            if wave > 0.55:
                val += 0.18
            if shimmer > 0.8:
                val += 0.12
            if d_sun < 1.0 and wave > 0.25:
                val += 0.45 * (1 - d_sun)
            if val <= 0.02:
                continue
            base = SEA[y - HORIZON]
            rr = clamp(base[0] + val * 190)
            gg = clamp(base[1] + val * 140)
            bb = clamp(base[2] + val * 120)
            buf[y * W + x] = idx_of(rr, gg, bb)

    return buf


def build_gif(path):
    pal = make_palette()
    out = bytearray()
    out += b"GIF89a"
    # Logical Screen Descriptor: 全局调色板, 256 色
    out += struct.pack("<HHBBB", W, H, 0xF7, 0, 0)
    out += pal
    # Netscape 循环扩展（无限循环）
    out += b"\x21\xFF\x0BNETSCAPE2.0\x03\x01\x00\x00\x00"
    delay = int(100 / FPS)
    for f in range(FRAMES):
        frame = render_frame(f / FRAMES)
        comp = lzw_encode(frame, 8)
        # Graphic Control Extension: disposal=1, 无透明色
        out += struct.pack("<BBBBHBB", 0x21, 0xF9, 0x04, 0x04, delay, 0, 0)
        # Image Descriptor
        out += struct.pack("<BHHHHB", 0x2C, 0, 0, W, H, 0)
        out += bytes((8,))
        out += pack_subblocks(comp)
    out += b"\x3B"
    with open(path, "wb") as fh:
        fh.write(out)


if __name__ == "__main__":
    dest = sys.argv[1] if len(sys.argv) > 1 else "simple_sunset.gif"
    build_gif(dest)
    print("wrote", dest)
