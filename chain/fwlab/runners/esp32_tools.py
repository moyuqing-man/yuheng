# -*- coding: utf-8 -*-
"""ESP32-S3 工具发现、flasher_args 与固定镜像布局的共用辅助。

通用 target/镜像/报告契约不在这里复制；本模块只处理 esptool/QEMU 的实际
参数和用户工具目录。工具路径来自 PATH、标准 PlatformIO 用户目录或管理员/
用户显式配置，不属于项目输入路径，也绝不因此接受调用方传入的任意命令。
"""

from __future__ import annotations

import os
import re
import shutil
import sys
from dataclasses import dataclass
from pathlib import Path
from typing import Any, Mapping, Sequence

from .. import common
from . import build_info as _build_info

TARGET_PART = "ESP32-S3"
IMAGE_OFFSETS = {"bootloader": 0x0, "partitions": 0x8000, "app": 0x10000}
IMAGE_NAMES = {
    "bootloader": "bootloader.bin",
    "partitions": "partitions.bin",
    "app": "app.bin",
}
DEFAULT_FLASH_MODE = "dio"
DEFAULT_FLASH_FREQ = "80m"
DEFAULT_FLASH_SIZE = "8MB"
FLASH_MODES = {"qio", "qout", "dio", "dout"}
FLASH_FREQS = {"80m", "60m", "48m", "40m", "30m", "26m", "24m", "20m", "16m", "15m", "12m"}
MAX_MERGED_BYTES = 16 * 1024 * 1024
PORT_RE = re.compile(r"^COM\d+$", re.IGNORECASE)
VERSION_RE = re.compile(r"(?:esptool\.py\s+|qemu-system-[a-z0-9]+\s+version\s+)?v?(\d+\.\d+(?:\.\d+)?[^\s,]*)", re.IGNORECASE)


@dataclass(frozen=True)
class ToolRef:
    path: Path
    path_kind: str
    version: str
    python_script: bool = False

    @property
    def public_name(self) -> str:
        return "esptool.py" if self.python_script else self.path.name

    def version_args(self) -> list[str]:
        return ["version"] if self.python_script else ["--version"]

    def command_prefix(self, *, public: bool = False) -> list[str]:
        if public:
            return ["python", "esptool.py"] if self.python_script else [self.path.name]
        if self.python_script:
            return [sys.executable, str(self.path)]
        return [str(self.path)]


def _version_from_output(output: str) -> str:
    text = "\n".join(line.strip() for line in output.splitlines() if line.strip())
    if not text:
        return ""
    match = VERSION_RE.search(text)
    return match.group(1) if match else text.splitlines()[0][:200]


def _probe_version(path: Path, *, python_script: bool, timeout: float = 8.0) -> str:
    argv = (
        [sys.executable, str(path), "version"]
        if python_script
        else [str(path), "--version"]
    )
    try:
        completed = common.run_argv(argv, timeout=timeout)
    except common.FwlabError as exc:
        raise common.FwlabError(
            "FW_TOOL_UNSUPPORTED", f"工具存在但无法执行版本探测: {path.name}: {exc.message}",
            details={"cause": exc.code},
        ) from exc
    output = "\n".join(part for part in (completed.stdout, completed.stderr) if part)
    if completed.returncode != 0:
        first = output.strip().splitlines()[-1] if output.strip() else f"exit={completed.returncode}"
        raise common.FwlabError(
            "FW_TOOL_UNSUPPORTED", f"工具版本命令失败: {path.name}: {first[:300]}"
        )
    version = _version_from_output(output)
    if not version:
        raise common.FwlabError("FW_TOOL_UNSUPPORTED", f"工具未输出版本: {path.name}")
    return version


def platformio_core_dir() -> Path:
    configured = os.environ.get("PLATFORMIO_CORE_DIR")
    if configured:
        return Path(configured).expanduser()
    return Path.home() / ".platformio"


def _esptool_candidates() -> list[tuple[Path, str, bool]]:
    rows: list[tuple[Path, str, bool]] = []
    configured = os.environ.get("YUHENG_ESPTOOL_PY")
    if configured:
        candidate = Path(configured).expanduser()
        if not candidate.is_absolute() or not candidate.is_file():
            raise common.FwlabError(
                "FW_TOOL_MISSING", "YUHENG_ESPTOOL_PY 必须指向已存在的 esptool.py 绝对路径"
            )
        rows.append((candidate, "configured", candidate.suffix.lower() == ".py"))
        return rows
    for name in ("esptool.py", "esptool"):
        found = shutil.which(name)
        if found:
            path = Path(found)
            rows.append((path, "PATH", path.suffix.lower() == ".py"))
    package = platformio_core_dir() / "packages" / "tool-esptoolpy"
    for name in ("esptool.py", "esptool.exe"):
        candidate = package / name
        if candidate.is_file():
            rows.append((candidate, "configured", name.endswith(".py")))
    return rows


def find_esptool(*, verify_version: bool = True) -> ToolRef:
    candidates = _esptool_candidates()
    if not candidates:
        raise common.FwlabError(
            "FW_TOOL_MISSING",
            "未找到 esptool；可将其加入 PATH，或由用户配置 YUHENG_ESPTOOL_PY；不会自动下载安装",
        )
    errors: list[str] = []
    for path, kind, python_script in candidates:
        try:
            version = _probe_version(path, python_script=python_script) if verify_version else "unknown"
            return ToolRef(path.resolve(strict=True), kind, version, python_script)
        except common.FwlabError as exc:
            errors.append(f"{path.name}: {exc.message}")
    raise common.FwlabError(
        "FW_TOOL_UNSUPPORTED", "esptool 候选均不可用", details={"errors": errors[:4]}
    )


def _qemu_candidates() -> list[tuple[Path, str]]:
    exe = "qemu-system-xtensa.exe" if os.name == "nt" else "qemu-system-xtensa"
    configured = os.environ.get("YUHENG_QEMU_XTENSA")
    if configured:
        candidate = Path(configured).expanduser()
        if not candidate.is_absolute() or not candidate.is_file():
            raise common.FwlabError(
                "FW_TOOL_MISSING",
                "YUHENG_QEMU_XTENSA 必须指向本机已安装 qemu-system-xtensa 可执行文件的绝对路径",
            )
        return [(candidate, "configured")]

    found = shutil.which("qemu-system-xtensa") or shutil.which(exe)
    rows: list[tuple[Path, str]] = []
    if found:
        rows.append((Path(found), "PATH"))

    home = Path.home()
    local = home / "AppData" / "Local"
    bases = [
        home / ".espressif" / "tools",
        platformio_core_dir() / "packages",
        home / "tools",
        home / "scoop" / "apps",
        local / "Programs",
        local / "qemu",
        Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "qemu",
        Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Espressif",
    ]
    direct = [
        Path("C:/qemu") / exe,
        Path("C:/Program Files/qemu") / exe,
    ]
    for path in direct:
        if path.is_file():
            rows.append((path, "configured"))
    patterns = (
        exe,
        f"qemu/bin/{exe}",
        f"qemu-xtensa/bin/{exe}",
        f"qemu-xtensa/**/{exe}",
        f"tool-qemu-xtensa/**/{exe}",
        f"qemu*/**/{exe}",
    )
    for base in bases:
        if not base.is_dir():
            continue
        for pattern in patterns:
            try:
                for path in sorted(base.glob(pattern)):
                    if path.is_file():
                        rows.append((path, "configured"))
            except (OSError, RuntimeError):
                continue
    unique: dict[str, tuple[Path, str]] = {}
    for path, kind in rows:
        try:
            key = str(path.resolve(strict=True))
        except OSError:
            continue
        unique.setdefault(key, (path.resolve(strict=True), kind))
    return list(unique.values())


def find_qemu(*, verify_version: bool = True) -> ToolRef:
    candidates = _qemu_candidates()
    if not candidates:
        raise common.FwlabError(
            "FW_TOOL_MISSING",
            "未找到 qemu-system-xtensa；请由用户安装并配置 YUHENG_QEMU_XTENSA 或加入 PATH；不会自动下载",
        )
    errors: list[str] = []
    for path, kind in candidates:
        try:
            version = _probe_version(path, python_script=False) if verify_version else "unknown"
            return ToolRef(path, kind, version, False)
        except common.FwlabError as exc:
            errors.append(f"{path.name}: {exc.message}")
    raise common.FwlabError(
        "FW_TOOL_UNSUPPORTED", "QEMU 候选均不可执行", details={"errors": errors[:4]}
    )


def validate_port(port: str | None) -> str:
    if not isinstance(port, str) or not port.strip():
        raise common.FwlabError(
            "FW_PORT_NOT_FOUND",
            "必须显式选择串口；不会自动选择第一个 COM 口，也不会退化为 QEMU/visual",
        )
    value = port.strip()
    if os.name == "nt":
        if not PORT_RE.fullmatch(value):
            raise common.FwlabError("FW_INPUT_INVALID", "Windows 串口必须形如 COM12")
        return value.upper()
    if not re.fullmatch(r"/dev/[A-Za-z0-9_./-]+", value):
        raise common.FwlabError("FW_INPUT_INVALID", "串口必须是显式 /dev/... 设备路径")
    return value


def _flash_bytes(value: Any) -> int | None:
    if isinstance(value, int) and not isinstance(value, bool):
        return value
    if not isinstance(value, str):
        return None
    text = value.strip().upper().replace(" ", "")
    match = re.fullmatch(r"(\d+)(KB|MB|B)?", text)
    if not match:
        return None
    number = int(match.group(1))
    unit = match.group(2) or "B"
    return number * {"B": 1, "KB": 1024, "MB": 1024 * 1024}[unit]


def normalize_flash_settings(
    raw: Mapping[str, Any] | None,
    target: Mapping[str, Any],
) -> dict[str, str]:
    values = raw or {}
    mode = str(values.get("flash_mode") or values.get("mode") or DEFAULT_FLASH_MODE).lower()
    freq = str(values.get("flash_freq") or values.get("freq") or DEFAULT_FLASH_FREQ).lower()
    size_raw = values.get("flash_size") or values.get("size") or DEFAULT_FLASH_SIZE
    if mode not in FLASH_MODES:
        raise common.FwlabError("FW_IMAGE_INVALID", f"flasher_args flash_mode 非法: {mode!r}")
    if freq not in FLASH_FREQS:
        raise common.FwlabError("FW_IMAGE_INVALID", f"flasher_args flash_freq 非法: {freq!r}")
    size_bytes = _flash_bytes(size_raw)
    expected = int(target["mcu"]["flash_bytes"])
    if size_bytes != expected:
        raise common.FwlabError(
            "FW_FLASH_SIZE_MISMATCH",
            f"flasher flash_size={size_raw!r} 与 target {expected} bytes 不一致",
            details={"actual_bytes": size_bytes, "expected_bytes": expected},
        )
    size_label = f"{expected // (1024 * 1024)}MB"
    return {"flash_mode": mode, "flash_freq": freq, "flash_size": size_label}


def build_info_path(firmware_root: Path, target_id: str) -> Path:
    if not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,63}", target_id):
        raise common.FwlabError("FW_TARGET_INVALID", "非法 target id")
    return common.resolve_inside(
        firmware_root, f"fwlab/build-info/{target_id}.json"
    )


def validate_build_info_outputs(
    *,
    target: Mapping[str, Any],
    firmware_root: Path,
    source_set_sha256: str,
    build_info: Mapping[str, Any],
) -> list[dict[str, Any]]:
    """校验“本次成功构建”记录与当前源码/固定输出逐字节绑定。

    返回可传给 images.build_manifest 的 build 摘要。只接受 target 固定
    output path，不接受调用方临时指定文件或哈希。
    """
    from .. import source_hash

    if not isinstance(build_info, Mapping):
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info 必须是对象")
    if build_info.get("schema") != "yuheng/fwlab-build-info@1":
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info schema 非法")
    if build_info.get("target_id") != target["id"]:
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info target_id 不匹配")
    recorded_source = build_info.get("source_set_sha256")
    if not isinstance(recorded_source, str) or not common.HEX64_RE.match(recorded_source):
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info.source_set_sha256 非法")
    if recorded_source.lower() != source_set_sha256:
        raise common.FwlabError(
            "FW_SOURCE_DIRTY",
            "当前源码集与本次 build-info 不一致；旧构建已失效，请重新执行成功 build",
            details={
                "build_info_source_set_sha256": recorded_source.lower(),
                "current_source_set_sha256": source_set_sha256,
            },
        )
    finished = build_info.get("build_finished_at") or build_info.get("finished_at")
    try:
        common.parse_iso_datetime(finished)
    except (ValueError, TypeError) as exc:
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID", "build-info 缺少带时区的 build_finished_at"
        ) from exc

    rows = build_info.get("outputs")
    if not isinstance(rows, list):
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info.outputs 必须是数组")
    by_path: dict[str, Mapping[str, Any]] = {}
    for index, row in enumerate(rows):
        if not isinstance(row, Mapping):
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"outputs[{index}] 必须是对象")
        rel = source_hash._normalize_rel(row.get("path"), f"build-info.outputs[{index}].path")
        if rel in by_path:
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"build-info output path 重复: {rel}")
        by_path[rel] = row

    expected_paths: set[str] = set()
    for output in target["build"]["outputs"]:
        rel = source_hash._normalize_rel(output["path"], "build.outputs[].path")
        expected_paths.add(rel)
        row = by_path.get(rel)
        if row is None:
            raise common.FwlabError(
                "FW_BUILD_INFO_INVALID", f"build-info 缺少 output 绑定: {rel}"
            )
        expected_size = row.get("size_bytes")
        expected_hash = row.get("sha256")
        if not isinstance(expected_size, int) or isinstance(expected_size, bool) or expected_size < 0:
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"{rel}: size_bytes 非法")
        if not isinstance(expected_hash, str) or not common.HEX64_RE.match(expected_hash):
            raise common.FwlabError("FW_BUILD_INFO_INVALID", f"{rel}: sha256 非法")
        path = common.resolve_inside(firmware_root, rel)
        if not path.is_file():
            raise common.FwlabError("FW_IMAGE_MISSING", f"build-info 绑定镜像不存在: {rel}")
        actual_size = path.stat().st_size
        actual_hash = common.sha256_file(path)
        if actual_size != expected_size:
            raise common.FwlabError(
                "FW_BUILD_INFO_INVALID",
                f"{rel}: 当前大小 {actual_size} 与 build-info {expected_size} 不一致",
            )
        if actual_hash != expected_hash.lower():
            raise common.FwlabError(
                "FW_BUILD_INFO_INVALID",
                f"{rel}: 当前 SHA-256 与 build-info 不一致；不能用旧清单冒充新构建",
            )
    extra = set(by_path) - expected_paths
    if extra:
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID", f"build-info 含 target 未声明 output: {sorted(extra)}"
        )
    return {
        "tool": str(build_info.get("tool") or "platformio"),
        "version": str(build_info.get("version") or ""),
        "build_id": build_info.get("build_id"),
        "pio_version": build_info.get("pio_version"),
        "gcc_version": build_info.get("gcc_version"),
        "flasher_args_path": build_info.get("flasher_args_path"),
        "flash": build_info.get("flash"),
        "build_finished_at": finished,
    }


def record_successful_build(
    *,
    target: Mapping[str, Any],
    firmware_root: Path,
    source_set_sha256: str,
    script_info: Mapping[str, Any],
) -> dict[str, Any]:
    """build 进程成功后立即绑定源码集与实际 output；不用于旧记录翻新。"""
    from .. import source_hash

    if not isinstance(script_info, Mapping) or script_info.get("target_id") != target["id"]:
        raise common.FwlabError("FW_BUILD_INFO_INVALID", "构建脚本未返回匹配 target 的 build-info")
    info = dict(script_info)
    info.update({
        "schema": "yuheng/fwlab-build-info@1",
        "target_id": target["id"],
        "source_set_sha256": source_set_sha256,
        "build_finished_at": common.utc_now_iso(),
        "outputs": [],
    })
    for output in target["build"]["outputs"]:
        rel = source_hash._normalize_rel(output["path"], "build.outputs[].path")
        path = common.resolve_inside(firmware_root, rel)
        if not path.is_file():
            raise common.FwlabError("FW_IMAGE_MISSING", f"构建成功但 output 不存在: {rel}")
        size = path.stat().st_size
        if size <= 0:
            raise common.FwlabError("FW_IMAGE_INVALID", f"构建 output 为 0 字节: {rel}")
        info["outputs"].append({
            "path": rel,
            "size_bytes": size,
            "sha256": common.sha256_file(path),
        })
    path = build_info_path(firmware_root, target["id"])
    common.write_json_atomic(path, info)
    return info


def requested_build_info_path(
    *, target: Mapping[str, Any], firmware_root: Path, value: Any
) -> Path:
    rel = f"fwlab/build-info/{target['id']}.json"
    if not isinstance(value, str) or value.replace("\\", "/") != rel:
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID",
            f"manifest 必须通过 --build-info {rel} 指定本次构建记录，不接受其他路径",
        )
    return build_info_path(firmware_root, target["id"])


def finalize_manifest_from_build_info(
    target: Mapping[str, Any],
    firmware_root: Path,
    *,
    project_root: Path,
    work_root: Path | None,
    build_info_path: Path | None = None,
) -> tuple[dict[str, Any], dict[str, Any], Path]:
    """唯一的公开清单收尾入口：build 成功后或显式 manifest 命令使用。"""
    from .. import images, source_hash

    info_path = build_info_path or globals()["build_info_path"](firmware_root, target["id"])
    # 不允许调用方用任意路径替代 target 固定的 build-info。
    fixed = globals()["build_info_path"](firmware_root, target["id"])
    if Path(info_path).resolve(strict=False) != fixed.resolve(strict=False):
        raise common.FwlabError("FW_PATH_UNSAFE", "只允许 target 固定的 fwlab/build-info 路径")
    if not info_path.is_file():
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID",
            "缺少成功 build 生成的 build-info；请先执行 fwlab build，不能仅凭现有 bin 生成清单",
        )
    build_info = common.read_json(info_path)
    current = source_hash.compute_source_set(target, firmware_root)
    build_section = validate_build_info_outputs(
        target=target,
        firmware_root=firmware_root,
        source_set_sha256=current["source_set_sha256"],
        build_info=build_info,
    )
    manifest = images.build_manifest(
        target, firmware_root, build_section,
        project_root=project_root, work_root=work_root,
    )
    destination = images.resolve_manifest_path(
        target, project_root, work_root, firmware_root, for_write=True
    )
    return manifest, build_info, destination


# P4 测试/调用保留原导入路径；P5 起构建记录实现由 target 无关模块承担。
build_info_path = _build_info.build_info_path
requested_build_info_path = _build_info.requested_build_info_path
validate_build_info_outputs = _build_info.validate_build_info_outputs
record_successful_build = _build_info.record_successful_build
finalize_manifest_from_build_info = _build_info.finalize_manifest_from_build_info


def load_flasher_layout(
    firmware_root: Path,
    target: Mapping[str, Any],
    manifest: Mapping[str, Any],
) -> tuple[dict[str, str], dict[str, Any]]:
    """读取本次 build-info 指向的真实 flasher_args，并校验三个固定偏移。"""
    info_path = build_info_path(firmware_root, target["id"])
    build_info: dict[str, Any] = {}
    flasher_doc: dict[str, Any] = {}
    flasher_path: Path | None = None
    if info_path.is_file():
        raw_info = common.read_json(info_path)
        if not isinstance(raw_info, dict) or raw_info.get("target_id") != target["id"]:
            raise common.FwlabError("FW_BUILD_INFO_INVALID", "build-info target_id 不匹配")
        build_info = raw_info
        rel = raw_info.get("flasher_args_path")
        if isinstance(rel, str) and rel:
            flasher_path = common.resolve_inside(firmware_root, rel)
            if flasher_path.is_file():
                raw_flasher = common.read_json(flasher_path)
                if isinstance(raw_flasher, dict):
                    flasher_doc = raw_flasher
    elif os.environ.get("FWLAB_REQUIRE_BUILD_INFO", "1") == "1":
        raise common.FwlabError(
            "FW_BUILD_INFO_INVALID",
            f"缺少本次构建信息 {info_path.name}；请先重新执行 fwlab build",
        )

    settings_raw: dict[str, Any] = {}
    # build-info 是脚本复制的摘要；以本次真实 flasher_args 为权威来源，
    # 不能让旧摘要覆盖新构建参数。
    for source in (
        build_info.get("flash"),
        flasher_doc,
        flasher_doc.get("flash_settings"),
    ):
        if isinstance(source, Mapping):
            for key in ("flash_mode", "flash_freq", "flash_size"):
                if key in source and source[key] not in (None, ""):
                    settings_raw[key] = source[key]
    settings = normalize_flash_settings(settings_raw, target)

    flash_files = flasher_doc.get("flash_files") if isinstance(flasher_doc, dict) else None
    offsets: dict[int, str] = {}
    if isinstance(flash_files, Mapping):
        for raw_offset, filename in flash_files.items():
            try:
                offset = int(str(raw_offset), 0)
            except ValueError:
                continue
            if isinstance(filename, str):
                offsets[offset] = filename
    for role, expected in IMAGE_OFFSETS.items():
        if offsets and expected not in offsets:
            raise common.FwlabError(
                "FW_IMAGE_INVALID",
                f"flasher_args.flash_files 缺少 {role} 偏移 0x{expected:x}",
            )

    manifest_offsets: dict[str, int] = {}
    for row in manifest.get("images", []):
        if isinstance(row, dict) and row.get("role") in IMAGE_OFFSETS:
            manifest_offsets[row["role"]] = int(str(row["flash_offset"]), 16)
    for role, expected in IMAGE_OFFSETS.items():
        if manifest_offsets.get(role) != expected:
            raise common.FwlabError(
                "FW_IMAGE_INVALID",
                f"target/manifest 中 {role} 偏移必须为 0x{expected:x}",
            )
    evidence = {
        "build_info_path": f"fwlab/build-info/{target['id']}.json",
        "flasher_args_path": (
            flasher_path.relative_to(firmware_root).as_posix()
            if flasher_path is not None and flasher_path.is_relative_to(firmware_root)
            else None
        ),
        "flasher_offsets": {
            role: f"0x{expected:x}" for role, expected in IMAGE_OFFSETS.items()
        },
    }
    return settings, evidence


def manifest_image_files(
    firmware_root: Path, manifest: Mapping[str, Any]
) -> list[dict[str, Any]]:
    rows: list[dict[str, Any]] = []
    for role in ("bootloader", "partitions", "app"):
        row = next(
            (item for item in manifest.get("images", [])
             if isinstance(item, dict) and item.get("role") == role),
            None,
        )
        if row is None:
            raise common.FwlabError("FW_IMAGE_INVALID", f"清单缺少 {role}")
        path = common.resolve_inside(firmware_root, row["path"])
        if not path.is_file() or path.stat().st_size == 0:
            raise common.FwlabError("FW_IMAGE_MISSING", f"{role} 镜像不存在或为空")
        rows.append({
            "role": role,
            "path": path,
            "relative_path": path.relative_to(firmware_root).as_posix(),
            "offset": IMAGE_OFFSETS[role],
            "flash_offset": f"0x{IMAGE_OFFSETS[role]:x}",
        })
    return rows


def public_argv(argv: Sequence[str], *, task_dir: Path | None = None) -> list[str]:
    """去掉解释器/用户工具绝对路径；任务文件改为任务相对路径。"""
    result: list[str] = []
    for index, arg in enumerate(argv):
        text = str(arg)
        candidate = Path(text)
        if task_dir is not None and candidate.is_absolute():
            try:
                text = candidate.resolve(strict=False).relative_to(task_dir.resolve()).as_posix()
            except (OSError, ValueError):
                if index == 0:
                    text = Path(text).name
                elif text.endswith("esptool.py"):
                    text = "esptool.py"
                else:
                    text = Path(text).name if any(sep in text for sep in ("/", "\\")) else text
        elif index == 0:
            text = Path(text).name
        result.append(text)
    return result


def append_text(path: Path, text: str) -> None:
    if not text:
        return
    common.ensure_dir(path.parent)
    with open(path, "a", encoding="utf-8", newline="") as handle:
        handle.write(text)
