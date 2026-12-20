#!/usr/bin/env python3
"""Generate digits.npz from scikit-learn's bundled digits dataset (offline).

Run this on a machine where scikit-learn is installed. load_digits() reads
data bundled with scikit-learn; it performs no network download.

Source (per scikit-learn documentation): a copy of the test set of the UCI
Machine Learning Repository dataset "Optical Recognition of Handwritten
Digits" (https://archive.ics.uci.edu/ml/datasets/Optical+Recognition+of+Handwritten+Digits).
scikit-learn is distributed under the BSD 3-Clause License.
"""
from pathlib import Path

import numpy as np
from sklearn.datasets import load_digits

data = load_digits()
x = data.data.astype(np.uint8)  # (1797, 64), integer pixel values 0..16, 8x8 images
y = data.target.astype(np.uint8)  # (1797,), labels 0..9
assert x.shape == (1797, 64) and y.shape == (1797,)
out = Path(__file__).with_name("digits.npz")
np.savez_compressed(out, x=x, y=y)
print(f"wrote {out} x={x.shape} y={y.shape}")
