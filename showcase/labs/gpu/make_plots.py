#!/usr/bin/env python3
"""Render loss curve and prediction grid from a finished training run.

Inputs are the files train_gpu.py wrote (results.json, predictions.csv)
plus digits.npz. This step is optional post-processing on any machine
with matplotlib; training itself needs only torch + numpy in the
LabWeaver GPU container.

Usage: python3 make_plots.py [--data digits.npz] [--results results/results.json]
       [--predictions results/predictions.csv] [--out results]
"""
import argparse
import csv
import json
from pathlib import Path

import matplotlib
matplotlib.use("Agg")
import matplotlib.pyplot as plt
import numpy as np

HERE = Path(__file__).resolve().parent


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--data", default=str(HERE / "digits.npz"))
    ap.add_argument("--results", default=str(HERE / "results" / "results.json"))
    ap.add_argument("--predictions", default=str(HERE / "results" / "predictions.csv"))
    ap.add_argument("--out", default=str(HERE / "results"))
    args = ap.parse_args()

    results = json.loads(Path(args.results).read_text())
    out = Path(args.out)
    out.mkdir(parents=True, exist_ok=True)

    hist = results["history"]
    epochs = [r["epoch"] for r in hist]
    fig, ax = plt.subplots(figsize=(10, 5.6))
    ax.plot(epochs, [r["trainLoss"] for r in hist], marker="o", ms=3, label="train loss")
    ax.plot(epochs, [r["testLoss"] for r in hist], marker="o", ms=3, label="test loss")
    ax.set_xlabel("epoch")
    ax.set_ylabel("cross-entropy loss")
    ax.set_title(f"Handwritten digits CNN on {results['device']['name']} "
                 f"(torch {results['device']['torch']}, CUDA {results['device']['cuda']})")
    ax.legend()
    ax.grid(True, alpha=0.3)
    ax2 = ax.twinx()
    ax2.plot(epochs, [r["testAcc"] for r in hist], color="gray", ls="--", marker="s", ms=3, label="test accuracy")
    ax2.set_ylabel("test accuracy")
    ax2.set_ylim(0.8, 1.01)
    fig.text(0.01, 0.01,
             f"final test {results['testCorrect']}/{results['testTotal']} = {results['finalTestAccuracy']:.4f}   "
             f"train {results['split']['train']} / test {results['split']['test']} seed {results['split']['seed']}",
             fontsize=9)
    fig.tight_layout(rect=(0, 0.04, 1, 1))
    fig.savefig(out / "loss_curve.png", dpi=160)
    plt.close(fig)

    data = np.load(args.data)
    x = data["x"].reshape(-1, 8, 8)
    rows = list(csv.DictReader(open(args.predictions)))
    wrong = [r for r in rows if r["correct"] != "True"]
    chosen = rows[:14] + wrong[:2]
    fig, axes = plt.subplots(4, 4, figsize=(8, 8))
    for ax, row in zip(axes.ravel(), chosen):
        idx = int(row["datasetIndex"])
        ok = row["correct"] == "True"
        ax.imshow(x[idx], cmap="gray_r", vmin=0, vmax=16)
        ax.set_title(f"true {row['trueLabel']} pred {row['predLabel']} {'OK' if ok else 'WRONG'}",
                     color="#15803d" if ok else "#dc2626", fontsize=11)
        ax.set_xticks([]); ax.set_yticks([])
    for ax in axes.ravel()[len(chosen):]:
        ax.axis("off")
    fig.suptitle(f"Test-set predictions on {results['device']['name']}: "
                 f"{results['testCorrect']}/{results['testTotal']} correct\n"
                 "(first 14 test samples + incorrect examples)", fontsize=12)
    fig.tight_layout(rect=(0, 0, 1, 0.94))
    fig.savefig(out / "prediction_grid.png", dpi=160)
    plt.close(fig)
    print(f"wrote {out / 'loss_curve.png'} and {out / 'prediction_grid.png'} "
          f"(wrong in test set: {len(wrong)}, shown: {min(2, len(wrong))})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
