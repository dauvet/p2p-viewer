import tempfile
import unittest
from pathlib import Path

import cv2
import numpy as np

from measure import decode, measure, sampler, summarize


def bars(index):
    pixels = [0]
    for bit in f"{(index * 101) % 256:08b}":
        pixels.extend([int(bit), 1-int(bit)])
    pixels.append(1)
    return np.repeat(np.uint8(pixels) * 200 + 20, 12)


class TimingTests(unittest.TestCase):
    def test_codes(self):
        frame = np.zeros((24, 216, 3), dtype=np.uint8)
        samples = sampler(np.array([[6, 12], [210, 12]]), frame.shape)
        for code in range(256):
            frame[:] = bars(code)[None, :, None]
            self.assertEqual(decode(frame, samples), code)
        frame[:, 12:24] = 110
        self.assertIsNone(decode(frame, samples))
        frame[:, 12:24] = frame[:, 24:36]
        self.assertIsNone(decode(frame, samples))

    def test_video(self):
        with tempfile.TemporaryDirectory() as folder:
            path = str(Path(folder) / "pair.avi")
            writer = cv2.VideoWriter(path, cv2.VideoWriter_fourcc(*"MJPG"), 30, (432, 48))
            self.assertTrue(writer.isOpened())
            for i in range(250):
                left = i // 10
                right = max(0, i-3) // 10
                # Skip Mac state 7, so both 6->7 and 7->8 are unavailable.
                frame = np.zeros((48, 432, 3), dtype=np.uint8)
                frame[:, :216] = bars(left)[None, :, None]
                frame[:, 216:] = bars(6 if right == 7 else right)[None, :, None]
                writer.write(frame)
            writer.release()
            video = cv2.VideoCapture(path)
            try:
                rows = measure(video, np.array([6, 24, 210, 24, 222, 24, 426, 24]))
            finally:
                video.release()
            self.assertEqual(len(rows), 22)
            self.assertEqual(rows[-1], (24, 240, 243))
            self.assertEqual(summarize(rows, 240), (12.5, 12.5, 0))

    def test_negative_and_tail(self):
        rows = [(1, 5, 4)] + [(i, 10, 12) for i in range(2, 19)] + [(19, 10, 16), (20, 10, 18)]
        self.assertEqual(summarize(rows, 1000), (2, 6, 1))


if __name__ == "__main__":
    unittest.main()
