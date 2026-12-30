#!/usr/bin/env python3
"""把日落场景做成带配乐的 MP4 视频和单独的 MP3 音频。

用法:
  python3 tools/make_simple_video.py [--fps 24] [--seconds 6] [--out simple_sunset.mp4] [--mp3 simple_sunset.mp3]

编码后端:
  1) ffmpeg（优先；用环境变量 FFMPEG=/path/to/ffmpeg 或 PATH 里的 ffmpeg）-> H.264 + AAC 的 MP4，兼容性最好
  2) 系统 GStreamer（gst-launch-1.0）-> AV1 + AAC 的 MP4（注意：本机的 vp9enc 不可用，输出为空）
"""
import argparse
import math
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import wave
import zlib

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import make_simple_gif as scene  # 复用场景渲染函数

W, H = scene.W, scene.H
SR = 44100


# ---------- PNG 帧输出 ----------

def write_png(indices, palette, path):
    raw = bytearray()
    for y in range(H):
        raw.append(0)
        row = y * W
        for x in range(W):
            i = indices[row + x] * 3
            raw += palette[i:i + 3]

    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)

    png = (b"\x89PNG\r\n\x1a\n"
           + chunk(b"IHDR", struct.pack(">IIBBBBB", W, H, 8, 2, 0, 0, 0))
           + chunk(b"IDAT", zlib.compress(bytes(raw), 6))
           + chunk(b"IEND", b""))
    with open(path, "wb") as fh:
        fh.write(png)


# ---------- RGB 索引帧 -> I420（GStreamer 后端用） ----------

def write_i420(indices, palette, fh):
    """BT.601 limited range，2x2 色度下采样。"""
    Y = bytearray(W * H)
    for y in range(H):
        row = y * W
        for x in range(W):
            j = indices[row + x] * 3
            r, g, b = palette[j], palette[j + 1], palette[j + 2]
            v = int(16 + (65.738 * r + 129.057 * g + 25.064 * b) / 256)
            Y[row + x] = 0 if v < 0 else 255 if v > 255 else v
    U = bytearray((W // 2) * (H // 2))
    V = bytearray((W // 2) * (H // 2))
    for y in range(0, H, 2):
        for x in range(0, W, 2):
            r = g = b = 0
            for dy in (0, 1):
                for dx in (0, 1):
                    j = indices[(y + dy) * W + x + dx] * 3
                    r += palette[j]
                    g += palette[j + 1]
                    b += palette[j + 2]
            r >>= 2
            g >>= 2
            b >>= 2
            k = (y // 2) * (W // 2) + x // 2
            u = int(128 + (-37.945 * r - 74.494 * g + 112.439 * b) / 256)
            v = int(128 + (112.439 * r - 94.154 * g - 18.285 * b) / 256)
            U[k] = 0 if u < 0 else 255 if u > 255 else u
            V[k] = 0 if v < 0 else 255 if v > 255 else v
    fh.write(Y)
    fh.write(U)
    fh.write(V)


# ---------- 简单配乐合成 ----------

def synth_audio(seconds, path):
    """柔和的海边氛围：铺底和弦 + 五声音阶拨弦 + 低通噪声海浪。返回 WAV 路径。"""
    n = int(SR * seconds)
    buf = [0.0] * n

    def add(t0, dur, freq, amp, attack=0.01, decay=0.0):
        i0 = int(t0 * SR)
        i1 = min(n, int((t0 + dur) * SR))
        if i0 >= n:
            return
        w = 2 * math.pi * freq / SR
        for i in range(i0, i1):
            t = (i - i0) / SR
            env = 1.0
            if t < attack:
                env = t / attack
            if decay > 0:
                env *= math.exp(-t * decay)
            rem = (i1 - i) / SR
            if rem < 0.03:
                env *= rem / 0.03
            buf[i] += amp * env * (math.sin(w * (i - i0)) + 0.25 * math.sin(2 * w * (i - i0)))

    chords = [
        (130.81, 164.81, 196.00),  # C
        (110.00, 130.81, 164.81),  # Am
        (87.31, 110.00, 130.81),   # F
        (98.00, 123.47, 146.83),   # G
    ]
    seg = seconds / 3.0  # 和声跟随 3 秒一轮的场景
    k = 0
    t0 = 0.0
    while t0 < seconds:
        ch = chords[k % len(chords)]
        for f in ch:
            add(t0, min(seg, seconds - t0), f, 0.055, attack=0.6)
        t0 += seg
        k += 1

    scale = [523.25, 587.33, 659.25, 783.99, 880.00, 1046.50]
    pattern = [0, 2, 1, 3, 2, 4, 3, 5, 4, 2, 1, 3]
    step = 0.5
    for j in range(int(seconds / step)):
        add(j * step, 1.4, scale[pattern[j % len(pattern)]], 0.075, attack=0.008, decay=3.2)

    seed = 1234567
    lp = 0.0
    for i in range(n):
        seed = (seed * 1103515245 + 12345) & 0x7FFFFFFF
        noise = (seed / 0x3FFFFFFF) - 1.0
        lp = lp * 0.985 + noise * 0.015
        swell = 0.5 + 0.5 * math.sin(2 * math.pi * i / (SR * 3.0))
        buf[i] += lp * 0.06 * swell

    peak = max(1e-9, max(abs(v) for v in buf))
    gain = 0.85 / peak if peak > 0.85 else 1.0
    with wave.open(path, "wb") as wf:
        wf.setnchannels(2)
        wf.setsampwidth(2)
        wf.setframerate(SR)
        frames = bytearray()
        for v in buf:
            s = max(-1.0, min(1.0, v * gain))
            s16 = int(s * 32000)
            frames += struct.pack("<hh", s16, s16)
        wf.writeframes(bytes(frames))


# ---------- 编码后端 ----------

def run(cmd):
    print("+", " ".join(cmd))
    r = subprocess.run(cmd, capture_output=True, text=True)
    if r.returncode != 0:
        sys.stderr.write(r.stderr[-2000:] + "\n")
        raise SystemExit(f"command failed: {cmd[0]}")


def find_ffmpeg():
    cand = os.environ.get("FFMPEG")
    if cand and os.path.exists(cand):
        return cand
    return shutil.which("ffmpeg")


def encode_ffmpeg(ff, frames_dir, wav, out_mp4, out_mp3, fps):
    run([
        ff, "-y", "-hide_banner", "-loglevel", "error",
        "-framerate", str(fps), "-i", os.path.join(frames_dir, "f_%04d.png"),
        "-i", wav,
        "-c:v", "libx264", "-preset", "medium", "-crf", "20", "-pix_fmt", "yuv420p",
        "-c:a", "aac", "-b:a", "128k", "-shortest",
        "-movflags", "+faststart", out_mp4,
    ])
    if out_mp3:
        run([ff, "-y", "-hide_banner", "-loglevel", "error", "-i", wav,
             "-c:a", "libmp3lame", "-b:a", "128k", out_mp3])


def encode_gstreamer(frames_dir, wav, out_mp4, out_mp3, fps, nframes):
    # 本机 vp9enc 输出为空，改用 av1enc；输入走 raw I420 文件最稳
    i420 = os.path.join(frames_dir, "video.i420")
    pal = scene.make_palette()
    with open(i420, "wb") as fh:
        for i in range(nframes):
            t = (i / fps) / 3.0
            write_i420(scene.render_frame(t), pal, fh)
    run([
        "gst-launch-1.0", "-q",
        "mp4mux", "name=m", "faststart=true", "!", "filesink", f"location={out_mp4}",
        "filesrc", f"location={i420}", "!", "rawvideoparse", f"width={W}", f"height={H}",
        "format=i420", f"framerate={fps}/1", "!", "av1enc", "cpu-used=8", "!",
        "queue", "!", "m.video_%u",
        "filesrc", f"location={wav}", "!", "wavparse", "!", "audioconvert", "!",
        "audioresample", "!", "audio/x-raw,rate=44100,channels=2", "!",
        "fdkaacenc", "bitrate=128000", "!", "queue", "!", "m.audio_%u",
    ])
    if out_mp3:
        run([
            "gst-launch-1.0", "-q",
            "filesrc", f"location={wav}", "!", "wavparse", "!", "audioconvert", "!",
            "audio/x-raw,rate=44100,channels=2", "!", "lamemp3enc", "target=bitrate",
            "bitrate=128", "cbr=true", "!", "filesink", f"location={out_mp3}",
        ])


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--fps", type=int, default=24)
    ap.add_argument("--seconds", type=float, default=6.0)
    ap.add_argument("--out", default="simple_sunset.mp4")
    ap.add_argument("--mp3", default="simple_sunset.mp3")
    ap.add_argument("--frames-dir", default="", help="保留 PNG 帧到此目录（默认临时目录）")
    args = ap.parse_args()

    ff = find_ffmpeg()
    if not ff and not shutil.which("gst-launch-1.0"):
        raise SystemExit("需要 ffmpeg（推荐）或 gst-launch-1.0（GStreamer）")

    nframes = int(round(args.fps * args.seconds))
    tmp = tempfile.mkdtemp(prefix="sunset_frames_")
    frames_dir = args.frames_dir or tmp
    os.makedirs(frames_dir, exist_ok=True)
    pal = scene.make_palette()
    for i in range(nframes):
        t = (i / args.fps) / 3.0  # 场景 3 秒一轮，云持续飘动
        write_png(scene.render_frame(t), pal, os.path.join(frames_dir, f"f_{i:04d}.png"))
    print(f"rendered {nframes} frames -> {frames_dir}")

    wav = os.path.join(tmp, "audio.wav")
    synth_audio(args.seconds, wav)
    print("audio ->", wav)

    out_mp4 = os.path.abspath(args.out)
    out_mp3 = os.path.abspath(args.mp3) if args.mp3 else None
    if ff:
        print("backend: ffmpeg", ff)
        encode_ffmpeg(ff, frames_dir, wav, out_mp4, out_mp3, args.fps)
    else:
        print("backend: gstreamer (av1)")
        encode_gstreamer(frames_dir, wav, out_mp4, out_mp3, args.fps, nframes)
    print("mp4 ->", out_mp4)
    if out_mp3:
        print("mp3 ->", out_mp3)

    if not args.frames_dir:
        shutil.rmtree(tmp, ignore_errors=True)


if __name__ == "__main__":
    main()
