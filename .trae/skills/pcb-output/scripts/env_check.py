"""步骤 1：环境自检。决定走"kicad-cli 导出"还是"直接吃 Gerber 包"。

内置 Gerber/钻孔解析与 SVG 渲染是默认路径，缺 KiCad 不阻断；只有显式 --require-kicad 才阻断。
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import platform
import shutil
import subprocess
import sys

from pcb_common import save_json


def module_version(name: str):
    if importlib.util.find_spec(name) is None:
        return None
    try:
        mod = __import__(name)
        return getattr(mod, "__version__", "installed")
    except Exception as exc:  # pragma: no cover
        return f"error: {exc}"


def tool_version(cmd, args=("--version",)):
    exe = shutil.which(cmd)
    if not exe:
        return {"present": False, "path": None, "version": None}
    try:
        out = subprocess.run([exe, *args], capture_output=True, text=True, timeout=20)
        ver = (out.stdout or out.stderr).strip().splitlines()
        return {"present": True, "path": exe, "version": ver[0] if ver else "unknown"}
    except Exception as exc:  # pragma: no cover
        return {"present": True, "path": exe, "version": f"error: {exc}"}


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--require-kicad", action="store_true", help="工程模式必须能调用 kicad-cli")
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    deps = {name: module_version(name) for name in ("yaml", "PIL", "numpy", "gerbonara", "pygerber")}
    kicad = tool_version("kicad-cli")
    kikit = tool_version("kikit", ("--version",))
    node = tool_version("node", ("--version",))

    warnings = []
    if not kicad["present"]:
        warnings.append("未找到 kicad-cli：工程模式不可用，请直接提供 Gerber/钻孔包（内置解析器接管）")
    if not kikit["present"]:
        warnings.append("未找到 KiKit：拼板需人工或外部工具完成，本技能只做校验")
    if deps["PIL"] is None:
        warnings.append("未安装 Pillow：预览输出 SVG，不出 PNG")
    if deps["gerbonara"] is None:
        warnings.append("未安装 gerbonara：使用内置 Gerber 解析（不支持光圈宏/复杂圆弧展开）")

    mode = "project" if kicad["present"] else "gerber"
    blocking = bool(args.require_kicad and not kicad["present"])

    report = {
        "python": platform.python_version(),
        "platform": platform.platform(),
        "mode": mode,
        "backend": {
            "kicad_cli": kicad,
            "kikit": kikit,
            "node": node,
        },
        "deps": deps,
        "features": {
            "gerber_parse": "builtin",
            "drill_parse": "builtin",
            "svg_render": True,
            "png_render": deps["PIL"] is not None,
            "panelize": kikit["present"],
            "kicad_export": kicad["present"],
        },
        "blocking": blocking,
        "warnings": warnings,
        "notes": [
            "内置解析器只覆盖 RS-274X 常用子集：光圈宏与圆弧按端点近似，结果会写入 warnings。",
            "工程模式（kicad-cli 存在时）可先导出 Gerber/钻孔/DRC，再交给同一套门禁。",
        ],
    }
    save_json(args.out, report)
    print(json.dumps(report, ensure_ascii=False, indent=2))
    sys.exit(2 if blocking else 0)


if __name__ == "__main__":
    main()