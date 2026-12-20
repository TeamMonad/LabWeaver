#!/usr/bin/env python3
"""手写数字分类训练（PyTorch，真实 GPU）。

在本机离线运行：读取同目录 digits.npz（由 make_data.py 从
scikit-learn 内置 digits 数据生成，见 README 的来源与许可说明），
按固定随机种子做分层训练/测试拆分，用一个小 CNN 在 GPU 上训练，
逐轮打印 train/test loss 与准确率，最后写出 results.json、
predictions.csv 与 loss_curve.svg。

设备不是 Tesla P40（计算能力 6.1）时直接退出，绝不退回 CPU 冒充。
容器镜像提供 torch 与 numpy；本脚本不需要 sklearn 或 matplotlib。
"""
import argparse
import csv
import hashlib
import json
import time
from pathlib import Path

import numpy as np
import torch
import torch.nn as nn

HERE = Path(__file__).resolve().parent


def fixed_split(y: np.ndarray, seed: int = 42, test_fraction: float = 0.2):
    """分层拆分：每类用同一 RandomState 打乱，前 20% 作测试。"""
    rng = np.random.RandomState(seed)
    train_idx, test_idx = [], []
    for cls in range(10):
        idx = np.flatnonzero(y == cls)
        idx = idx[rng.permutation(len(idx))]
        n_test = int(round(len(idx) * test_fraction))
        test_idx.extend(idx[:n_test].tolist())
        train_idx.extend(idx[n_test:].tolist())
    train_idx = np.array(train_idx)[rng.permutation(len(train_idx))]
    test_idx = np.array(test_idx)[rng.permutation(len(test_idx))]
    return train_idx, test_idx


class Net(nn.Module):
    def __init__(self):
        super().__init__()
        self.features = nn.Sequential(
            nn.Conv2d(1, 32, 3, padding=1), nn.ReLU(),
            nn.Conv2d(32, 64, 3, padding=1), nn.ReLU(),
            nn.MaxPool2d(2),  # 8x8 -> 4x4
        )
        self.classifier = nn.Sequential(
            nn.Flatten(),
            nn.Linear(64 * 4 * 4, 128), nn.ReLU(),
            nn.Linear(128, 10),
        )

    def forward(self, x):
        return self.classifier(self.features(x))


def loss_curve_svg(history, path: Path) -> None:
    """纯 Python 生成损失曲线 SVG（容器内无需 matplotlib）。"""
    w, h, ml, mr, mt, mb = 720, 420, 64, 16, 28, 52
    pw, ph = w - ml - mr, h - mt - mb
    losses = [r["trainLoss"] for r in history] + [r["testLoss"] for r in history]
    ymax = max(losses) * 1.1 or 1.0
    n = len(history)

    def pt(i, v):
        return ml + pw * i / max(n - 1, 1), mt + ph * (1 - v / ymax)

    def poly(key, color):
        pts = " ".join(f"{pt(i, r[key])[0]:.1f},{pt(i, r[key])[1]:.1f}" for i, r in enumerate(history))
        return f'<polyline points="{pts}" fill="none" stroke="{color}" stroke-width="2.5"/>'

    grid = "".join(
        f'<line x1="{ml}" y1="{mt + ph * i / 4:.1f}" x2="{ml + pw}" y2="{mt + ph * i / 4:.1f}" stroke="#ddd"/>'
        for i in range(5))
    labels = "".join(
        f'<text x="{ml + pw * i / max(n - 1, 1):.1f}" y="{h - 22}" font-size="12" text-anchor="middle">{i + 1}</text>'
        for i in range(n))
    svg = f"""<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}">
<rect width="100%" height="100%" fill="white"/>
<text x="{ml}" y="18" font-size="16">Digits CNN — loss by epoch (GPU)</text>
{grid}
<line x1="{ml}" y1="{mt}" x2="{ml}" y2="{mt + ph}" stroke="#333"/>
<line x1="{ml}" y1="{mt + ph}" x2="{ml + pw}" y2="{mt + ph}" stroke="#333"/>
<text x="8" y="{mt + 4}" font-size="12">{ymax:.2f}</text>
<text x="8" y="{mt + ph:.0f}" font-size="12">0</text>
{poly("trainLoss", "#2563eb")}{poly("testLoss", "#dc2626")}
<text x="{ml + pw - 190}" y="{mt + 18}" font-size="13" fill="#2563eb">— train loss</text>
<text x="{ml + pw - 190}" y="{mt + 38}" font-size="13" fill="#dc2626">— test loss</text>
<text x="{ml + pw // 2}" y="{h - 4}" font-size="13" text-anchor="middle">epoch</text>
{labels}
</svg>
"""
    path.write_text(svg)


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--epochs", type=int, default=30)
    ap.add_argument("--seed", type=int, default=42)
    ap.add_argument("--batch", type=int, default=64)
    ap.add_argument("--lr", type=float, default=0.005)
    args = ap.parse_args()

    if not torch.cuda.is_available():
        raise SystemExit("CUDA 不可用：本训练必须在已分配的 GPU 容器中运行，拒绝用 CPU 代替。")
    device = torch.device("cuda", torch.cuda.current_device())
    name = torch.cuda.get_device_name(device)
    capability = torch.cuda.get_device_capability(device)
    if "P40" not in name.split() or capability != (6, 1):
        raise SystemExit(f"期望 Tesla P40 (6,1)，实际 {name} {capability}；拒绝在其它或虚假设备上宣称结果。")
    print(f"device: {name} capability={capability} torch={torch.__version__} cuda={torch.version.cuda}", flush=True)

    torch.manual_seed(args.seed)
    npz_path = HERE / "digits.npz"
    data = np.load(npz_path)
    x = data["x"].astype(np.float32) / 16.0  # 像素 0..16 归一化
    y = data["y"].astype(np.int64)
    train_idx, test_idx = fixed_split(y, seed=args.seed)
    print(f"data: {x.shape} train={len(train_idx)} test={len(test_idx)} seed={args.seed}", flush=True)

    def tensors(idx):
        imgs = torch.from_numpy(x[idx].reshape(-1, 1, 8, 8)).to(device)
        labels = torch.from_numpy(y[idx]).to(device)
        return imgs, labels

    x_train, y_train = tensors(train_idx)
    x_test, y_test = tensors(test_idx)

    model = Net().to(device)
    opt = torch.optim.Adam(model.parameters(), lr=args.lr)
    loss_fn = nn.CrossEntropyLoss()
    history = []
    started = time.time()
    for epoch in range(1, args.epochs + 1):
        model.train()
        perm = torch.randperm(len(x_train), device=device)
        train_loss, seen = 0.0, 0
        for i in range(0, len(x_train), args.batch):
            sel = perm[i:i + args.batch]
            opt.zero_grad()
            loss = loss_fn(model(x_train[sel]), y_train[sel])
            loss.backward()
            opt.step()
            train_loss += loss.item() * len(sel)
            seen += len(sel)
        model.eval()
        with torch.no_grad():
            def eval_split(xs, ys):
                losses, correct = 0.0, 0
                for i in range(0, len(xs), 256):
                    logits = model(xs[i:i + 256])
                    losses += loss_fn(logits, ys[i:i + 256]).item() * len(ys[i:i + 256])
                    correct += (logits.argmax(1) == ys[i:i + 256]).sum().item()
                return losses / len(xs), correct / len(xs)
            test_loss, test_acc = eval_split(x_test, y_test)
            _, train_acc = eval_split(x_train, y_train)
        row = {"epoch": epoch, "trainLoss": round(train_loss / seen, 6),
               "trainAcc": round(train_acc, 6), "testLoss": round(test_loss, 6),
               "testAcc": round(test_acc, 6)}
        history.append(row)
        print(f"epoch {epoch:02d}/{args.epochs} train_loss={row['trainLoss']:.4f} "
              f"train_acc={row['trainAcc']:.4f} test_loss={row['testLoss']:.4f} "
              f"test_acc={row['testAcc']:.4f} elapsed={time.time() - started:.1f}s", flush=True)

    model.eval()
    with torch.no_grad():
        preds = torch.cat([model(x_test[i:i + 256]).argmax(1) for i in range(0, len(x_test), 256)]).cpu().numpy()
    correct = int((preds == y[test_idx]).sum())
    with open(HERE / "predictions.csv", "w", newline="") as f:
        wcsv = csv.writer(f)
        wcsv.writerow(["testPosition", "datasetIndex", "trueLabel", "predLabel", "correct"])
        for pos, (idx, pred) in enumerate(zip(test_idx.tolist(), preds.tolist())):
            wcsv.writerow([pos, idx, int(y[idx]), int(pred), int(pred) == int(y[idx])])
    print("first16 predictions (true->pred): " +
          ", ".join(f"{int(y[i])}->{int(p)}" for i, p in zip(test_idx[:16], preds[:16])), flush=True)

    results = {
        "device": {"name": name, "capability": list(capability),
                   "torch": torch.__version__, "cuda": torch.version.cuda},
        "data": {"file": "digits.npz", "sha256": hashlib.sha256(npz_path.read_bytes()).hexdigest(),
                 "samples": int(len(y)), "shapePerSample": [8, 8]},
        "split": {"seed": args.seed, "train": int(len(train_idx)), "test": int(len(test_idx)),
                  "method": "stratified per class, RandomState(seed), first 20% of each class as test"},
        "training": {"epochs": args.epochs, "batch": args.batch, "lr": args.lr,
                     "optimizer": "Adam", "model": "Conv(1->32)->Conv(32->64)->MaxPool2->Linear(1024->128)->Linear(128->10)",
                     "elapsedSeconds": round(time.time() - started, 3)},
        "history": history,
        "finalTestAccuracy": round(correct / len(test_idx), 6),
        "testCorrect": correct, "testTotal": int(len(test_idx)),
    }
    (HERE / "results.json").write_text(json.dumps(results, indent=2))
    loss_curve_svg(history, HERE / "loss_curve.svg")
    print("RESULTS_JSON_BEGIN")
    print(json.dumps(results))
    print("RESULTS_JSON_END")
    print(f"done: test_acc={results['finalTestAccuracy']:.4f} ({correct}/{len(test_idx)}) "
          f"elapsed={results['training']['elapsedSeconds']}s wrote results.json predictions.csv loss_curve.svg")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
