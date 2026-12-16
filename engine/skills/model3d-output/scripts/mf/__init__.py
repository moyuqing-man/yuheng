"""meshforge 内核：纯 numpy 自建的轻量 3D 建模 / 拆合 / 烘焙 / 自检内核。

设计约束（见 references/toolchain-spec.md）：
- 必装依赖只有 numpy / Pillow / scipy，避免"下载依赖"成为前置条件。
- MIT/Apache 开源工具（manifold3d / xatlas / trimesh）只作为**可选加速后端**：
  存在就用，不存在自动回退到自建实现，功能不缺项。
"""

from __future__ import annotations

__version__ = "1.0.0"

OPTIONAL_BACKENDS: dict[str, bool] = {}


def _probe() -> dict[str, bool]:
    import importlib.util

    for name in ("manifold3d", "xatlas", "trimesh"):
        OPTIONAL_BACKENDS[name] = importlib.util.find_spec(name) is not None
    return dict(OPTIONAL_BACKENDS)


def backends() -> dict[str, bool]:
    return _probe()


def has(module: str) -> bool:
    return backends().get(module, False)