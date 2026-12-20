# GPU 训练示例：手写数字分类（PyTorch · Tesla P40）

在 LabWeaver 的 P40 GPU 容器里，用 PyTorch 训练一个小 CNN 识别手写数字
（8×8 灰度图、10 类）。数据离线随包，训练固定随机种子拆分，脚本强制
校验真实设备：没有分配到 P40 时直接退出，绝不退回 CPU 冒充结果。

## 本次真实运行结果（results/ 为当次原始输出）

| 项目 | 数值 |
|---|---|
| 设备 | Tesla P40（capability 6.1），PyTorch 2.14.1+cu126，CUDA 12.6 |
| 数据 | 1797 个样本；训练 1438 / 测试 359（种子 42 分层拆分） |
| 训练 | 30 轮，Adam，lr 0.005，batch 64；训练循环约 2.4 秒（不含容器启动） |
| 第 1 轮 | train loss 1.3097，test acc 0.8579 |
| 第 30 轮 | train loss 0.000069，test loss 0.0321，test acc 0.9889 |
| 最终测试 | **355/359 正确（98.89%）**，逐样本见 `results/predictions.csv` |

注意：同一脚本两次运行可能得到略有不同的结果（如 355 与 357 个正确），
因为 GPU 运算存在微小非确定性；请以你当次生成的 `results.json` 为准。
这是一个 8×8 小数据集的教学示例，准确率不能外推到 MNIST 或真实场景。

## 数据来源、许可与归属

- `digits.npz` 由 `make_data.py` 生成：调用 scikit-learn 内置的
  `load_digits()`，该数据随 scikit-learn 一起发布，生成过程不联网。
- 按 scikit-learn 文档，该数据是 UCI ML 仓库数据集
  “Optical Recognition of Handwritten Digits”的测试集副本
  （https://archive.ics.uci.edu/ml/datasets/Optical+Recognition+of+Handwritten+Digits）。
- scikit-learn 以 BSD 3-Clause 许可证发布；本包仅转存其 `x`（1797×64，
  像素整数 0–16）与 `y`（0–9）两个数组，`digits.npz` sha256 为
  `76785263733b0769cb9591eac8c40df834f0b607ce8b417d5dd08f0708988ac3`。

## 固定拆分规则

`train_gpu.py` 的 `fixed_split`：用 `numpy.RandomState(42)` 对每一类
分别打乱，取该类前 20%（round 后每类 35–37 个）作测试集，剩余作训练集，
两组再各自整体打乱。类分布与拆分完全可复现，不依赖 sklearn。

## 模型

小 CNN：Conv2d(1→32) → Conv2d(32→64) → MaxPool2（8×8→4×4）→
Linear(1024→128) → Linear(128→10)，交叉熵损失，Adam 优化。

## 操作步骤

1. 在 LabWeaver 中打开一个已分配 GPU（Tesla P40、独占模式）的 PyTorch
   工作区/容器终端；确认项目有 GPU 配额。若没有 P40 配额，本示例无法运行。
2. 把 `train_gpu.py` 与 `digits.npz` 上传到终端所在目录，例如：

   ```bash
   mkdir -p /workspace/gpu-demo
   # 用工作区的文件上传功能把这两个文件放进 /workspace/gpu-demo
   cd /workspace/gpu-demo
   ```

3. 先做设备校验（输出应包含 `Tesla P40` 与 `capability=[6, 1]`）：

   ```bash
   /usr/local/bin/check-pytorch-p40
   ```

4. 训练并观察逐轮 loss：

   ```bash
   python3 train_gpu.py --epochs 30
   ```

   终端从第一行就打印设备名与能力；若不是 P40，脚本会报错退出。
   训练结束写出 `results.json`、`predictions.csv`、`loss_curve.svg`。

5. （可选）在装有 matplotlib 的环境里画曲线与预测网格：

   ```bash
   python3 make_plots.py
   ```

6. 看结果：`results/loss_curve.png` 看 loss 是否下降并趋平；
   `results/prediction_grid.png` 对照原图与预测标签；
   `results/predictions.csv` 查每个测试样本的预测对错。

## 文件清单

| 文件 | 说明 |
|---|---|
| `train_gpu.py` | 训练脚本（只需 torch + numpy，容器镜像已提供） |
| `digits.npz` | 离线数据（见上方来源与哈希） |
| `make_data.py` | 从 sklearn 内置数据重新生成 `digits.npz`（需本机装 sklearn） |
| `make_plots.py` | 可选：由结果文件生成 PNG 曲线/预测图（需 matplotlib） |
| `results/results.json` | 当次运行的设备、拆分、逐轮 loss/准确率与最终结果 |
| `results/predictions.csv` | 359 个测试样本的逐个预测（datasetIndex 可回溯原图） |
| `results/loss_curve.svg` | 容器内纯 Python 生成的损失曲线 |
| `results/loss_curve.png`、`results/prediction_grid.png` | 结果文件后处理生成的 PNG |

## 常见问题

- **“期望 Tesla P40，拒绝……”**：容器没分配到 P40 或配额/节点不对，
  请换有 P40 配额的项目、删除后在 P40 节点组重建，不要改脚本绕过校验。
- **“CUDA 不可用”**：当前不是 GPU 容器，或 `python3` 不是镜像里的虚拟环境；
  镜像默认 PATH 已包含 `/opt/venv/bin`，可用 `which python3` 确认。
- **想换轮数/学习率**：`python3 train_gpu.py --epochs 10 --lr 0.01`，
  拆分种子保持 `--seed 42` 不变才便于和本文结果对比。
- **结束清理**：临时工作区用完应停止或删除容器（包括共享卷的回收确认），
  避免长期占用 GPU 配额。

## 反馈模板（复制填写，不会自动上传）

```text
场景：GPU 手写数字训练
步骤：复现的问题写在这里
实际结果：终端输出/截图要点（不要粘贴密钥、令牌、内网地址、UUID）
设备与模板：如 Tesla P40 容器、镜像名
期望：你希望怎样改进
```
