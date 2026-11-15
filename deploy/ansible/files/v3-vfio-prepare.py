#!/usr/bin/env python3
"""Exact-device V100 preparation. Never reboots, changes other groups, or stops services.

Usage: v3-vfio-prepare.py <pci-address> <iommu-group> (from the site vfio-gpu node).
"""
from pathlib import Path
import re
import subprocess
import sys

if len(sys.argv) != 3 or not re.fullmatch(r'[0-9a-f]{4}:[0-9a-f]{2}:[0-9a-f]{2}\.[0-7]', sys.argv[1]) or not sys.argv[2].isdigit():
    raise SystemExit('usage: v3-vfio-prepare.py <pci-address> <iommu-group>')
BDF, GROUP = sys.argv[1], sys.argv[2]
ROOT = Path('/sys/bus/pci/devices')
device = ROOT / BDF
if device.joinpath('vendor').read_text().strip() != '0x10de' or device.joinpath('device').read_text().strip() != '0x1db5':
    raise SystemExit('authorized V100 PCI identity mismatch')
group = device.joinpath('iommu_group').resolve(strict=True)
if group.name != GROUP or sorted(p.name for p in group.joinpath('devices').iterdir()) != [BDF]:
    raise SystemExit('STOP: IOMMU group differs or contains an unauthorized companion device')
matching = [p.name for p in ROOT.iterdir() if (p / 'vendor').read_text().strip() == '0x10de' and (p / 'device').read_text().strip() == '0x1db5']
if matching != [BDF]:
    raise SystemExit('STOP: vendor binding would affect more than the one authorized V100')
driver = (device / 'driver').resolve().name if (device / 'driver').exists() else None
if driver == 'vfio-pci':
    print('unchanged')
    raise SystemExit(0)
if driver != 'nvidia':
    raise SystemExit('STOP: unexpected GPU driver; operator diagnosis required')
processes = subprocess.check_output(['nvidia-smi', '--id=' + BDF, '--query-compute-apps=pid', '--format=csv,noheader'], text=True).strip()
if processes:
    raise SystemExit('STOP: V100 has active compute processes; no service may be stopped automatically')
subprocess.run(['modprobe', 'vfio-pci'], check=True)
(device / 'driver_override').write_text('vfio-pci\n')
(device / 'driver/unbind').write_text(BDF + '\n')
Path('/sys/bus/pci/drivers/vfio-pci/bind').write_text(BDF + '\n')
if device.joinpath('driver').resolve().name != 'vfio-pci':
    raise SystemExit('STOP: VFIO binding did not take effect')
# Persist the reviewed single-ID mapping for subsequent boots; no reboot/initramfs reset here.
Path('/etc/modprobe.d/labweaver-v100-vfio.conf').write_text('options vfio-pci ids=10de:1db5\nsoftdep nvidia pre: vfio-pci\n')
print('changed')
