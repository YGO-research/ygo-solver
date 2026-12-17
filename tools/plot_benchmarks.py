"""Render the README benchmark figures with Python and Pillow."""

import argparse
import csv
import math
import re
from functools import cache
from pathlib import Path
from statistics import median

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(__file__).resolve().parents[1]
DATA = ROOT / "docs" / "benchmarks"
BG, FG, MUTED, RULE = "#0A192C", "#F3F8FF", "#ABC2D9", "#28425C"
BEFORE, AFTER, GOLD = "#8DAEDB", "#43E0C4", "#FFCF70"
SCALE = 2

# Keep the historical measurements in one place: the paired table in the notes.
HISTORY = [
    ("关键帧", "关键帧与内核优化", "Keyframes and engine changes"),
    ("内存图", "内存图与后台写入", "In-memory graph and async writes"),
    ("增量规则", "增量规则与动态关键帧", "Incremental rules and caching"),
    ("完成后续共享", "复用等价分支（6 线程）", "Shared continuations (6 threads)"),
    ("同一轮新版", "自动并行（6 → 16 线程）", "Parallelism (6 to 16 threads)"),
]
FIXTURES = {
    "mo-ye": ("莫邪＋泰阿", "Mo Ye + Taia"),
    "gunkan": ("军贯", "Gunkan"),
    "sword-baronne": ("相剑对鲜花女男爵", "Swordsoul vs. Baronne"),
    "sky-tail": ("闪刀姬", "Sky Striker"),
    "ryzeal-tail": ("雷火沸动", "Ryzeal"),
    "sword-tail": ("相剑", "Swordsoul"),
    "branded-tail": ("烙印", "Branded"),
    "salam-tail": ("转生炎兽", "Salamangreat"),
}


def records(name):
    with (DATA / name).open(encoding="utf-8-sig", newline="") as handle:
        return list(csv.DictReader(handle))


def paired_times():
    notes = (ROOT / "docs" / "performance.md").read_text(encoding="utf-8")
    for prefix, zh, en in HISTORY:
        [(old, new)] = re.findall(
            rf"^\| {prefix}[^|]*\| ([\d.]+) 秒 \| ([\d.]+) 秒 \|", notes, re.MULTILINE
        )
        yield (zh, en), old, new


def paired_work():
    rows = [r for r in records("layouts.csv") if r["mode"] == "smart"]
    for key, names in FIXTURES.items():
        pair = []
        for build in ("old", "new"):
            group = [r for r in rows if r["fixture"] == key and r["build"] == build]
            if sorted(r["pair"] for r in group) != ["1", "2", "3"]:
                raise ValueError(f"Missing or duplicate measurements for {key}/{build}")
            pair.append(median(int(r["evaluated"]) for r in group))
        yield names, key.endswith("-tail"), *pair


def coverage():
    rows = [r for r in records("branded-ash.csv") if r["test"] == "time_5s"]
    results = {}
    for mode in ("smart", "fast"):
        for build in ("old", "new"):
            hands = []
            for hand in range(1, 6):
                runs = sorted(
                    (r for r in rows if r["mode"] == mode and r["build"] == build
                     and int(r["hand_id"]) == hand), key=lambda r: int(r["pair"])
                )
                if [r["pair"] for r in runs] != ["1", "2", "3"] or any(
                    r["stop"] != "time_budget" for r in runs
                ):
                    raise ValueError(f"Invalid 5 s comparison: {hand}/{mode}/{build}")
                hands.append(runs)
            # A shared result in two hands counts once in each. Hits count individual runs.
            counts = [sum(median(int(r[k]) for r in hand) for hand in hands)
                      for k in ("resources", "fields")]
            hits = [bool(r["first_mirrorjade"]) for hand in hands for r in hand]
            results[mode, build] = (*counts, hits)
    return results


@cache
def font(cjk, bold, size):
    if cjk:
        families = [("msyh.ttc", "msyhbd.ttc"),
                    ("NotoSansCJK-Regular.ttc", "NotoSansCJK-Bold.ttc"),
                    ("NotoSansSC-Regular.otf", "NotoSansSC-Bold.otf"),
                    ("PingFang.ttc", "PingFang.ttc")]
    else:
        families = [("segoeui.ttf", "segoeuib.ttf"),
                    ("Arial.ttf", "Arial Bold.ttf"),
                    ("DejaVuSans.ttf", "DejaVuSans-Bold.ttf")]
    for family in families:
        try:
            return ImageFont.truetype(family[bold], round(size * SCALE))
        except OSError:
            continue
    raise SystemExit("Install Noto Sans CJK and DejaVu Sans to render benchmark charts.")


def px(*coords):
    return tuple(round(x * SCALE) for x in coords)


class Figure:
    def __init__(self, english, narrow, height):
        self.en = english
        self.narrow = narrow
        self.w = 360 if narrow else 880
        self.pad = 17 if narrow else 28
        self.right = self.w - self.pad
        self.image = Image.new("RGB", px(self.w, height), BG)
        self.draw = ImageDraw.Draw(self.image)

    def tr(self, zh, en):
        return en if self.en else zh

    def text(self, x, y, value, size=16, color=FG, bold=False, anchor="l", limit=None):
        cjk = any(ord(c) >= 0x3000 for c in value)
        face = font(cjk, bold, size)
        left, top, right, bottom = self.draw.textbbox((0, 0), value, font=face)
        if limit and right - left > limit * SCALE:
            face = font(cjk, bold, max(11, size * limit * SCALE / (right - left) - 0.5))
            left, top, right, bottom = self.draw.textbbox((0, 0), value, font=face)
        width = right - left
        tx = round(x * SCALE - {"l": 0, "r": width, "m": width / 2}[anchor])
        ty = round(y * SCALE - (bottom - top) / 2)
        if tx < 0 or tx + width > self.image.width or (limit and width > limit * SCALE):
            raise ValueError(f"Label too wide: {value} ({width / SCALE} px)")
        self.draw.text((tx - left, ty - top), value, font=face, fill=color)

    def line(self, x1, y1, x2, y2, color=RULE, width=1):
        self.draw.line(px(x1, y1, x2, y2), fill=color, width=round(width * SCALE))

    def bar(self, x, y, length, height, color):
        self.draw.rectangle(px(x, y - height / 2, x + length, y + height / 2), fill=color)

    def dot(self, x, y, color, radius=5):
        box = px(x - radius, y - radius, x + radius, y + radius)
        if color == BEFORE:
            self.draw.rectangle(box, fill=color)
        else:
            self.draw.ellipse(box, fill=color)

    def heading(self, title, note, labels, *, show_key=False):
        self.text(self.pad, 26 if self.narrow else 32, title, 19 if self.narrow else 25,
                  bold=True, limit=self.w - 2 * self.pad)
        self.text(self.pad, 54 if self.narrow else 64, note, 13 if self.narrow else 16,
                  MUTED, limit=self.w - 2 * self.pad)
        if self.narrow or show_key:
            for i, (color, label) in enumerate(zip((BEFORE, AFTER), labels)):
                x = (self.pad if self.narrow else self.right - 191) + i * (95 if self.narrow else 104)
                y = 82 if self.narrow else 34
                self.dot(x + 4, y, color, 4.5)
                self.text(x + 17, y, label, 13 if self.narrow else 16, color, True)
        self.line(self.pad, 101 if self.narrow else 87, self.right, 101 if self.narrow else 87)

def efficiency(en, narrow):
    rows = list(paired_times())
    fig = Figure(en, narrow, 480 if narrow else 402)
    tr = fig.tr
    labels = tr("优化前", "Before"), tr("优化后", "After")
    fig.heading(tr("历次优化的搜索耗时", "Full-turn search time"),
                tr("相剑对鲜花女男爵  ·  各轮独立对照，单位为秒",
                   "Swordsoul vs. Baronne  ·  Separate trials in seconds"), labels)
    start, length = (17, 250) if narrow else (300, 254)
    cap = math.ceil(max(float(t) for _, a, b in rows for t in (a, b)) / 5) * 5
    if narrow:
        fig.text(fig.right, 82, tr("加速比", "Speedup"), 13, GOLD, True, "r")
    else:
        fig.text(fig.pad, 112, tr("优化项", "Change"), 15, MUTED)
        for x, label, color in [(650, labels[0], BEFORE), (747, labels[1], AFTER),
                                (fig.right, tr("加速比", "Speedup"), GOLD)]:
            fig.text(x, 112, label, 15, color, True, "r")
        for t in range(0, cap + 1, 15):
            x = start + length * t / cap
            fig.line(x, 129, x, 380)
            fig.text(x, 112, str(t), 14, MUTED, anchor="m")
    for i, (labels, old, new) in enumerate(rows):
        y = 123 + i * 72 if narrow else 153 + i * 52
        fig.text(fig.pad, y, labels[en], 13.5 if narrow else 16, bold=True,
                 limit=258 if narrow else 263)
        fig.text(fig.right, y, f"{float(old) / float(new):.2f}×",
                 15 if narrow else 18, GOLD, True, "r")
        for j, (value, color) in enumerate(((old, BEFORE), (new, AFTER))):
            center = y + (20 + 15 * j if narrow else 14 * j - 7)
            fig.bar(start, center, length * float(value) / cap, 7 if narrow else 9, color)
            fig.text(fig.right if narrow else 650 + j * 97, center if narrow else y,
                     value, 13 if narrow else 17, color, True, "r")
        if narrow and i < len(rows) - 1:
            fig.line(fig.pad, y + 50, fig.right, y + 50)
    return fig.image


def work(en, narrow):
    rows = list(paired_work())
    fig = Figure(en, narrow, 618 if narrow else 488)
    tr = fig.tr
    labels = tr("合并前", "Before"), tr("合并后", "After")
    fig.heading(tr("合并格位与攻守后的搜索规模", "Zone and position reductions"),
                tr("smart 模式  ·  实际推演次数，横轴为对数刻度",
                   "smart mode  ·  Responses evaluated, log scale"), labels)
    x0, x1 = (27, 267) if narrow else (237, 510)
    y0, stride = (126, 58) if narrow else (148, 40)
    if not narrow:
        for x, label, color, anchor in [
            (fig.pad, tr("测试局面", "Position"), MUTED, "l"),
            (625, labels[0], BEFORE, "r"),
            (742, labels[1], AFTER, "r"),
            (fig.right, tr("减少比例", "Reduction"), GOLD, "r"),
        ]:
            fig.text(x, 112, label, 15, color, True, anchor)
            if color in (BEFORE, AFTER):
                fig.dot(x - (57 if color == BEFORE and en else 55), 112, color, 4)
    else:
        fig.text(fig.right, 82, tr("减少比例", "Reduction"), 13, GOLD, True, "r")
    ticks = (["100", "1k", "10k", "100k", "1M", "10M"] if en else
             ["100", "1千", "1万", "10万", "100万", "1千万"])
    for n, label in enumerate(ticks):
        x = x0 + (x1 - x0) * n / 5
        if not narrow:
            fig.line(x, 130, x, 451)
        fig.text(x, 593 if narrow else 112, label, 12 if narrow else 13, MUTED, anchor="m")
    for i, (labels, tail, old, new) in enumerate(rows):
        y = y0 + i * stride
        label = labels[en] + (tr("（中途）", ", mid-turn") if tail else "")
        fig.text(fig.pad, y, label, 13.5 if narrow else 15.5, bold=True, limit=166 if narrow else 192)
        yy = y + 24 if narrow else y
        fig.text(fig.right, yy, f"{1 - new/old:.2%}", 13.5 if narrow else 16, GOLD, True, "r")
        if narrow:
            fig.line(x0, yy, x1, yy)
            for n in range(6):
                x = x0 + (x1 - x0) * n / 5
                fig.line(x, yy-3, x, yy+3)
            fig.text(268, y, "→", 14, MUTED, anchor="m")
        coords = [x0 + (x1 - x0) * (math.log10(v) - 2) / 5 for v in (old, new)]
        if min(coords) < x0 or max(coords) > x1:
            raise ValueError("Expand the log axis to include all measurements")
        fig.line(coords[0], yy, coords[1], yy, "#56899D", 3)
        for j, (value, color) in enumerate(((old, BEFORE), (new, AFTER))):
            fig.dot(coords[j], yy, color, 3.5 if abs(coords[0] - coords[1]) < 10 else 4.5)
            xx = (255 if j == 0 else fig.right) if narrow else 625 + 117 * j
            fig.text(xx, y, f"{value:,}", 13.5 if narrow else 16, color, True, "r")
    return fig.image

def budget(en, narrow):
    results = coverage()
    fig = Figure(en, narrow, 572 if narrow else 410)
    tr = fig.tr
    fig.heading(tr("烙印对灰流丽的限时搜索", "Branded vs. Ash Blossom"),
                tr("每手搜索 5 秒  ·  5 种起手，每手运行 3 次",
                   "5 seconds per search  ·  5 hands, 3 runs per hand"),
                (tr("旧版", "Before"), tr("新版", "After")), show_key=True)
    if not narrow:
        for x, name in [(28, tr("统计项", "Metric")), (219, "smart"), (553, "fast")]:
            fig.text(x, 115, name, 17, MUTED if x == 28 else FG, True)
    metrics = [tr("双方资源组合", "Resource groups"),
               tr("我方场面", "Distinct fields"),
               tr("冰剑龙留场", "Mirrorjade found")]
    for i, name in enumerate(metrics):
        y = 126 + 143*i if narrow else 172 + 75*i
        fig.text(fig.pad, y, name, 15 if narrow else 17, bold=True)
        if not narrow:
            fig.text(fig.pad, y+22, tr("5 手合计", "Sum across 5 hands") if i < 2
                     else tr("命中次数", "Runs with a hit"), 13, MUTED)
        for j, mode in enumerate(("smart", "fast")):
            x = 72 if narrow else 219 + 334*j
            middle = y + 36 + j*51 if narrow else y
            if narrow:
                fig.text(fig.pad, middle, mode, 14, MUTED, True)
            bar_width = 194 if narrow else 218
            for k, (build, color) in enumerate((("old", BEFORE), ("new", AFTER))):
                val = results[mode, build][i]
                center = middle + (k - 0.5) * (18 if narrow else 24)
                if i < 2:
                    cap = max(row[i] for row in results.values())
                    fig.bar(x, center, bar_width * val / cap, 9 if narrow else 13, color)
                    value = f"{val:,}"
                else:
                    # The gaps separate hands; columns within a hand follow trial order.
                    step = bar_width / 16
                    size = step * 0.75
                    for n, hit in enumerate(val):
                        left = x + step * (n + n // 3 * 0.3)
                        fig.bar(left, center, size, size, color if hit else RULE)
                    value = f"{sum(val)} / {len(val)}"
                fig.text(x + (271 if narrow else 299), center, value,
                         14 if narrow else 17, color, True, "r")
        fig.line(fig.pad, y + (117 if narrow else 38), fig.right, y + (117 if narrow else 38))
    note = tr("每 3 格代表同一起手。亮格表示该次搜索找到冰剑龙留场的路线。",
              "Each triplet represents one hand. A bright square marks a run that found Mirrorjade on the field.")
    if narrow:
        fig.text(fig.pad, 549, tr("每 3 格对应一手，亮格表示该次找到冰剑龙留场。",
                                  "3 squares per hand. Bright = Mirrorjade found."), 12.5, MUTED)
    else:
        fig.text(fig.pad, 384, note, 15, MUTED, limit=824)
    return fig.image


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "assets" / "benchmarks")
    out = parser.parse_args().output
    out.mkdir(parents=True, exist_ok=True)
    for name, draw in (("efficiency", efficiency), ("work", work), ("coverage", budget)):
        for en in (False, True):
            for narrow in (False, True):
                stem = name + ("-narrow" if narrow else "") + (".en" if en else "")
                draw(en, narrow).save(out / f"{stem}.png", optimize=True)


if __name__ == "__main__":
    main()
