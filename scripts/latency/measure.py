"""Offline display-to-display timing for target.html. Requires Python 3.9+ and opencv-python."""
import argparse
import csv
import math
from pathlib import Path

import cv2
import numpy as np


def calibrate(frame):
    scale = min(1, 1400 / frame.shape[1], 800 / frame.shape[0])
    preview = cv2.resize(frame, None, fx=scale, fy=scale)
    points = []
    title = "Bar centers: Windows L/R, Mac L/R (Esc cancels)"

    def click(event, x, y, flags, context):
        if event == cv2.EVENT_LBUTTONDOWN and len(points) < 4:
            points.append((round(x / scale), round(y / scale)))
            cv2.circle(preview, (x, y), 4, (0, 0, 255), -1)

    cv2.namedWindow(title)
    cv2.setMouseCallback(title, click)
    try:
        while len(points) < 4:
            cv2.imshow(title, preview)
            if cv2.waitKey(30) == 27 or cv2.getWindowProperty(title, cv2.WND_PROP_VISIBLE) < 1:
                raise ValueError("Calibration cancelled")
    finally:
        cv2.destroyAllWindows()
    return np.array(points)


def sampler(points, shape):
    centers = np.rint(np.linspace(*points, 18)).astype(int)
    radius = int(np.linalg.norm(points[1] - points[0]) / 17 / 5)
    if radius < 1 or (centers < radius).any() or (centers + radius >= shape[1::-1]).any():
        raise ValueError("Select both end bar centers at least 85 pixels apart inside each display")
    dy, dx = np.mgrid[-radius:radius+1, -radius:radius+1]
    x, y = centers.T
    return y[:, None] + dy.ravel(), x[:, None] + dx.ravel()


def decode(frame, indices):
    levels = frame[indices].mean(axis=(1, 2))
    span = levels[-1] - levels[0]
    if span < 50:
        return None
    data = (levels[1:-1] - levels[0]) / span
    if np.any((data > 0.35) & (data < 0.65)):
        return None
    bits = data > 0.5
    if np.any(bits[::2] == bits[1::2]):
        return None
    return (int(np.packbits(bits[::2])[0]) * pow(101, -1, 256)) % 256


class Track:
    def __init__(self):
        self.previous = None
        self.last = None
        self.events = {}

    def add(self, index, code):
        # Require two stable samples and backdate to the first. Exclude the
        # initial state and jumps: both displays must show the same transition.
        if code is not None and code == self.previous and code != self.last:
            if self.last is not None:
                if code < self.last:
                    raise ValueError("Sequence reversed or repeated. Use a single stable recording.")
                if code == self.last + 1:
                    self.events[code] = index - 1
            self.last = code
        self.previous = code


def measure(video, points):
    ok, frame = video.read()
    if not ok:
        raise ValueError("Cannot read video")
    if points is None:
        points = calibrate(frame)
        print("Reuse calibration with --points", *points.ravel())
    samples = [sampler(pair, frame.shape) for pair in points.reshape(2, 2, 2)]
    host, mac = Track(), Track()
    index = 0
    while ok:
        host.add(index, decode(frame, samples[0]))
        mac.add(index, decode(frame, samples[1]))
        index += 1
        ok, frame = video.read()
    common = sorted(host.events.keys() & mac.events.keys())
    if not common:
        raise ValueError("No shared transitions. Check calibration, camera stability and exposure.")
    print(f"Windows {len(host.events)} | Mac {len(mac.events)} | matched {len(common)}")
    return [(key, host.events[key], mac.events[key]) for key in common]


def summarize(rows, fps):
    delays = sorted((mac - host) * 1000 / fps for _, host, mac in rows)
    n = len(delays)
    return delays[(n-1)//2], delays[(95*n-1)//100], sum(d < 0 for d in delays)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("recording")
    parser.add_argument("--fps", required=True, type=float, help="Actual constant camera capture rate")
    parser.add_argument("--points", nargs=8, type=int, help="Windows L/R then Mac L/R, x y per center")
    parser.add_argument("--csv", type=Path, help="New file for paired camera frame indices")
    args = parser.parse_args()
    if not math.isfinite(args.fps) or args.fps <= 0:
        parser.error("Camera FPS must be positive and finite")
    video = cv2.VideoCapture(args.recording)
    try:
        rows = measure(video, np.array(args.points) if args.points else None)
        p50, p95, negative = summarize(rows, args.fps)
        print(f"Camera step {1000/args.fps:.3f} ms | p50 {p50:.3f} ms | p95 {p95:.3f} ms")
        if negative:
            print(f"Warning: {negative} negative samples retained. Check display order and alignment.")
        if len(rows) < 20:
            print("Warning: fewer than 20 paired transitions")
        if args.csv:
            with args.csv.open("x", newline="", encoding="utf8") as out:
                writer = csv.writer(out)
                writer.writerow(["transition", "windows_frame", "mac_frame", "delay_ms"])
                for key, host, mac in rows:
                    writer.writerow([key, host, mac, (mac-host)*1000/args.fps])
    except (ValueError, OSError) as error:
        parser.error(str(error))
    finally:
        video.release()


if __name__ == "__main__":
    main()
