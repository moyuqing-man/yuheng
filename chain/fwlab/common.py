# -*- coding: utf-8 -*-
"""时间、UTF-8 JSON、原子写入、哈希、安全路径和子进程公共契约。"""

from __future__ import annotations

import hashlib
import json
import os
import re
import subprocess
import sys
import tempfile
import time
from datetime import datetime, timezone
from pathlib import Path
from typing import Any, Mapping, Sequence

HEX64_RE = re.compile(r"^[0-9a-f]{64}$")
HEX_INT_RE = re.compile(r"^0x[0-9a-fA-F]+$")

# 参数、路径和契约默认 2；各错误码只覆盖有明确故障类别的情况。
_EXIT_CODES = {
    "FW_PATH_UNSAFE": 2,
    "FW_TARGET_INVALID": 2,
    "FW_JSON_INVALID": 2,
    "FW_CONTRACT_INVALID": 2,
    "FW_INPUT_INVALID": 2,
    "FW_TOOL_MISSING": 3,
    "FW_IMAGE_MISSING": 3,
    "FW_IMAGE_MANIFEST_MISSING": 3,
    "FW_INPUT_MISSING": 3,
    "FW_HARDWARE_BLOCKED": 3,
    "FW_PACKAGE_PIN_UNVERIFIED": 3,
    "FW_PORT_NOT_FOUND": 3,
    "FW_PROBE_NOT_FOUND": 3,
    "FW_PLATFORM_UNVERIFIED": 3,
    "FW_BACKEND_UNAVAILABLE": 3,
    "FW_TOOL_UNSUPPORTED": 3,
    "FW_BUILD_SCRIPT_UNSUPPORTED": 3,
    "FW_NETLIST_MISSING": 3,
    "FW_PINMAP_MISSING": 3,
    "FW_BOARD_PINS_MISSING": 3,
    "FW_IMAGE_HASH_MISMATCH": 4,
    "FW_IMAGE_TOO_LARGE": 4,
    "FW_IMAGE_SET_MISMATCH": 4,
    "FW_MANIFEST_HASH_MISMATCH": 4,
    "FW_SOURCE_DIRTY": 4,
    "FW_CHIP_MISMATCH": 4,
    "FW_VOLTAGE_CHECK_FAILED": 4,
    "FW_PROBE_UNSUPPORTED": 2,
    "FW_CHIP_ID_FAILED": 5,
    "FW_FLASH_ID_FAILED": 5,
    "FW_FLASH_SIZE_MISMATCH": 4,
    "FW_SERIAL_BUSY": 5,
    "FW_SERIAL_OPEN_FAILED": 5,
    "FW_WRITE_FAILED": 5,
    "FW_VERIFY_FAILED": 5,
    "FW_RESET_FAILED": 5,
    "FW_MERGE_FAILED": 5,
    "FW_SIM_EARLY_EXIT": 5,
    "FW_SIM_NO_UART": 5,
    "FW_SIM_MARKER_MISSING": 5,
    "FW_SELFTEST_FAILED": 5,
    "FW_BOOT_MARKER_MISSING": 5,
    "FW_BUILD_FAILED": 5,
    "FW_BUILD_INFO_INVALID": 5,
    "FW_TARGET_MISMATCH": 4,
    "FW_SOURCE_MISSING": 4,
    "FW_PCB_CHECK_FAILED": 4,
    "FW_PCB_CHECK_MISSING": 3,
    "FW_SWD_MISSING": 4,
    "FW_UART_MISMATCH": 4,
    "FW_NETLIST_NET_MISSING": 4,
    "FW_COMPONENT_MISSING": 4,
    "FW_CONNECTOR_MISMATCH": 4,
    "FW_PINMAP_NET_MISMATCH": 4,
    "FW_BOARD_PINS_MISMATCH": 4,
    "FW_MCU_MISMATCH": 4,
    "FW_EXEC_FAILED": 5,
    "FW_TIMEOUT": 5,
    "FW_SIM_MARKER_MISSING": 5,
    "FW_REPORT_INVALID": 5,
    "FW_CANCELLED": 6,
    "FW_LOCKED": 6,
    "FW_REPORT_WRITE": 7,
    "FW_COPY_FAILED": 7,
}


class FwlabError(Exception):
    """可直接映射为 CLI JSON 错误信封的异常。"""

    def __init__(
        self,
        code: str,
        message: str,
        exit_code: int | None = None,
        details: Mapping[str, Any] | None = None,
    ) -> None:
        super().__init__(message)
        self.code = code
        self.message = message
        self.exit_code = int(exit_code or _EXIT_CODES.get(code, 2))
        self.details = dict(details or {})

    def as_dict(self) -> dict[str, Any]:
        result: dict[str, Any] = {"code": self.code, "message": self.message}
        for key, value in self.details.items():
            if value is not None:
                result[key] = value
        return result


def utc_now_iso() -> str:
    """带时区的 UTC 秒级时间，使用 Z 后缀。"""
    return datetime.now(timezone.utc).replace(microsecond=0).isoformat().replace("+00:00", "Z")


def local_now_iso() -> str:
    """带本地 UTC 偏移的 ISO-8601 时间，仅供展示或需要本地时间的记录。"""
    return datetime.now().astimezone().replace(microsecond=0).isoformat()


def parse_iso_datetime(value: str) -> datetime:
    if not isinstance(value, str) or not value.strip():
        raise ValueError("empty ISO timestamp")
    parsed = datetime.fromisoformat(value.strip().replace("Z", "+00:00"))
    if parsed.tzinfo is None:
        raise ValueError("timestamp must include timezone")
    return parsed


def ensure_dir(path: str | os.PathLike[str]) -> Path:
    directory = Path(path)
    directory.mkdir(parents=True, exist_ok=True)
    return directory


def read_json(path: str | os.PathLike[str]) -> Any:
    last_os_error: OSError | None = None
    raw = b""
    # Windows 上原子替换/杀毒扫描可能造成短暂 sharing violation；只读重试
    # 不改变语义，也不会把半写文件当作有效 JSON。
    for attempt in range(6):
        try:
            raw = Path(path).read_bytes()
            last_os_error = None
            break
        except FileNotFoundError as exc:
            raise FwlabError("FW_INPUT_MISSING", f"JSON 文件不存在: {path}") from exc
        except PermissionError as exc:
            last_os_error = exc
            if attempt < 5:
                time.sleep(0.02 * (attempt + 1))
                continue
        except OSError as exc:
            last_os_error = exc
            break
    if last_os_error is not None:
        raise FwlabError(
            "FW_INPUT_INVALID", f"无法读取 JSON 文件: {path}: {last_os_error}"
        ) from last_os_error
    try:
        return json.loads(raw.decode("utf-8-sig"))
    except (UnicodeDecodeError, json.JSONDecodeError) as exc:
        raise FwlabError("FW_JSON_INVALID", f"JSON 格式错误: {path}: {exc}") from exc


def json_bytes(data: Any, *, pretty: bool = True) -> bytes:
    if pretty:
        text = json.dumps(data, ensure_ascii=False, indent=2, allow_nan=False) + "\n"
    else:
        text = json.dumps(
            data, ensure_ascii=False, separators=(",", ":"), sort_keys=True, allow_nan=False
        )
    return text.encode("utf-8")


def write_json_atomic(path: str | os.PathLike[str], data: Any) -> Path:
    """同目录临时文件写入、flush/fsync 后 os.replace，避免半写 JSON。"""
    destination = Path(path)
    try:
        ensure_dir(destination.parent)
        fd, tmp_name = tempfile.mkstemp(
            prefix=f".{destination.name}.", suffix=".tmp", dir=str(destination.parent)
        )
        tmp_path = Path(tmp_name)
        try:
            with os.fdopen(fd, "wb") as handle:
                handle.write(json_bytes(data))
                handle.flush()
                os.fsync(handle.fileno())
            for attempt in range(6):
                try:
                    os.replace(tmp_path, destination)
                    break
                except PermissionError:
                    if attempt == 5:
                        raise
                    time.sleep(0.02 * (attempt + 1))
        finally:
            if tmp_path.exists():
                try:
                    tmp_path.unlink()
                except OSError:
                    pass
    except FwlabError:
        raise
    except (OSError, TypeError, ValueError) as exc:
        raise FwlabError(
            "FW_REPORT_WRITE", f"原子写入 JSON 失败: {destination}: {exc}"
        ) from exc
    return destination


def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sha256_file(path: str | os.PathLike[str]) -> str:
    digest = hashlib.sha256()
    try:
        with open(path, "rb") as handle:
            for chunk in iter(lambda: handle.read(1024 * 1024), b""):
                digest.update(chunk)
    except FileNotFoundError as exc:
        raise FwlabError("FW_IMAGE_MISSING", f"文件不存在: {path}") from exc
    except OSError as exc:
        raise FwlabError("FW_INPUT_INVALID", f"无法读取文件: {path}: {exc}") from exc
    return digest.hexdigest()


def _is_windows_absolute_or_unc(value: str) -> bool:
    if value.startswith(("/", "\\")):
        return True
    if len(value) >= 2 and value[1] == ":":
        return True
    # 完整/部分 UNC 与设备路径都不允许作为用户相对路径。
    if value.startswith("\\\\") or value.startswith("//"):
        return True
    return False


def _real_path_with_existing_parents(path: Path) -> Path:
    """解析完整候选路径（包括不存在的尾部）中的 symlink/junction。

    不能只检查 ``exists()``：Windows junction 在某些受限环境中可能返回 false，
    但 ``resolve(strict=False)`` 仍会解析其重定向目标。
    """
    resolved = path.resolve(strict=False)
    realpath = Path(os.path.realpath(os.fspath(path)))
    # 两者通常相同；保留 realpath 结果仅用于暴露 resolve 未覆盖的特殊重解析点。
    try:
        realpath.relative_to(resolved)
        return resolved
    except ValueError:
        # 不擅自选择“更安全”的一个：返回 realpath，让调用方做 containment。
        return realpath


def resolve_inside(
    root: str | os.PathLike[str],
    user_path: str | os.PathLike[str] | None = None,
    default: str | os.PathLike[str] | None = None,
) -> Path:
    """把用户相对路径约束在 root 内，并返回规范化绝对路径。

    user_path 为 None 时使用 default；两者都未提供或为空时拒绝。绝对盘符、
    斜杠开头路径、UNC、NUL 和 ``..`` 越界一律拒绝。存在的祖先目录会 realpath
    后再做 containment 检查，因此不存在的新文件也不能穿过既有 junction。
    """
    raw = user_path if user_path not in (None, "") else default
    if raw is None or raw == "":
        raise FwlabError("FW_PATH_UNSAFE", "未提供路径", details={"field": "path"})
    if isinstance(raw, bytes):
        try:
            raw = raw.decode("utf-8")
        except UnicodeDecodeError as exc:
            raise FwlabError("FW_PATH_UNSAFE", "路径不是有效 UTF-8") from exc
    text = os.fspath(raw)
    if "\x00" in text:
        raise FwlabError("FW_PATH_UNSAFE", "路径包含 NUL", details={"path": repr(text)})
    if _is_windows_absolute_or_unc(text):
        raise FwlabError(
            "FW_PATH_UNSAFE", f"只允许 root 内的相对路径: {text}",
            details={"path": text},
        )
    # 内部的 a/../b 可在完整规范化后仍位于 root 内；真正的越界由下面的
    # realpath + relative_to 检查拒绝。target 配置另有“不得包含 ..”的严校验。
    root_path = Path(root)
    try:
        root_real = root_path.resolve(strict=True)
    except (OSError, RuntimeError) as exc:
        raise FwlabError("FW_INPUT_MISSING", f"允许的根目录不存在: {root}") from exc
    if not root_real.is_dir():
        raise FwlabError("FW_PATH_UNSAFE", f"根目录不是目录: {root_real}")

    candidate = root_real / Path(text)
    try:
        resolved = _real_path_with_existing_parents(candidate)
        resolved.relative_to(root_real)
    except (ValueError, OSError, RuntimeError) as exc:
        raise FwlabError(
            "FW_PATH_UNSAFE", f"路径越出允许根目录或无法规范化: {text}",
            details={"path": text, "root": str(root_real)},
        ) from exc

    # 最终目标已存在时再解析一次，覆盖文件本身为 symlink 的情况。
    if resolved.exists() or resolved.is_symlink():
        try:
            final_real = resolved.resolve(strict=False)
            final_real.relative_to(root_real)
            resolved = final_real
        except (ValueError, OSError, RuntimeError) as exc:
            raise FwlabError(
                "FW_PATH_UNSAFE", f"路径符号链接逃逸: {text}", details={"path": text}
            ) from exc
    return resolved


def relative_posix(path: str | os.PathLike[str], root: str | os.PathLike[str]) -> str:
    try:
        return Path(path).resolve(strict=False).relative_to(Path(root).resolve(strict=True)).as_posix()
    except (ValueError, OSError) as exc:
        raise FwlabError("FW_PATH_UNSAFE", f"路径不在 root 内: {path}") from exc


def subprocess_env() -> dict[str, str]:
    env = os.environ.copy()
    env["PYTHONUTF8"] = "1"
    env["PYTHONIOENCODING"] = "utf-8"
    return env


def run_argv(
    argv: Sequence[str],
    *,
    cwd: str | os.PathLike[str] | None = None,
    timeout: float | None = None,
    env: Mapping[str, str] | None = None,
    capture_output: bool = True,
    check: bool = False,
) -> subprocess.CompletedProcess:
    """以 argv 数组、shell=False 和 UTF-8 环境运行外部工具。"""
    if not argv or not all(isinstance(arg, (str, os.PathLike)) for arg in argv):
        raise FwlabError("FW_INPUT_INVALID", "子进程 argv 必须是非空字符串数组")
    child_env = subprocess_env()
    if env:
        child_env.update({str(k): str(v) for k, v in env.items()})
    try:
        return subprocess.run(
            [os.fspath(arg) for arg in argv],
            cwd=os.fspath(cwd) if cwd is not None else None,
            shell=False,
            capture_output=capture_output,
            text=True,
            encoding="utf-8",
            errors="replace",
            timeout=timeout,
            env=child_env,
            check=check,
        )
    except subprocess.TimeoutExpired as exc:
        raise FwlabError("FW_TIMEOUT", f"外部工具超时: {argv[0]}") from exc
    except FileNotFoundError as exc:
        raise FwlabError("FW_TOOL_MISSING", f"外部工具不存在: {argv[0]}") from exc
    except OSError as exc:
        raise FwlabError("FW_EXEC_FAILED", f"外部工具启动失败: {argv[0]}: {exc}") from exc


def emit_json(payload: Mapping[str, Any]) -> None:
    sys.stdout.write(json.dumps(payload, ensure_ascii=False, sort_keys=False) + "\n")
    sys.stdout.flush()


def success(data: Any) -> dict[str, Any]:
    return {"ok": True, "data": data}


def failure(error: FwlabError) -> dict[str, Any]:
    return {"ok": False, "error": error.as_dict()}
