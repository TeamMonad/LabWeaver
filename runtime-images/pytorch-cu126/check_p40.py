#!/opt/venv/bin/python -I
"""Check eager CUDA kernels and matrix multiplication on the assigned P40."""
import json

import torch

if torch.__version__ != '2.14.1+cu126' or torch.version.cuda != '12.6':
    raise SystemExit('Expected PyTorch 2.14.1+cu126 and CUDA 12.6')
if not torch.cuda.is_available():
    raise SystemExit('CUDA is unavailable; allocate a P40 before running this check')

device = torch.device('cuda', torch.cuda.current_device())
name = torch.cuda.get_device_name(device)
capability = torch.cuda.get_device_capability(device)
if 'P40' not in name.split() or capability != (6, 1):
    raise SystemExit('The assigned CUDA device is not a P40 (compute capability 6.1)')

# Integer-valued FP32 inputs keep both the products and their sum exact.
row = torch.arange(1, 129, dtype=torch.float32, device=device)
expected = sum(i * i for i in range(1, 129))
squares = row.square().sum()
matrix = row.repeat(128, 1)
product = matrix @ matrix.T
torch.cuda.synchronize(device)
if squares.device != device or product.device != device or squares.item() != expected:
    raise SystemExit('CUDA sum of squares failed')
if product.shape != (128, 128) or not (product == expected).all().item():
    raise SystemExit('CUDA matrix multiplication failed')
print(json.dumps({'torch': torch.__version__, 'cuda': torch.version.cuda, 'device': name,
                  'capability': capability, 'sumOfSquares': expected, 'matmul': list(product.shape)}))
