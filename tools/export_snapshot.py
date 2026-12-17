#!/usr/bin/env python3
"""一键导出离线演示快照页（PC-40）。

产出 dist/snapshot/index.html + 资源目录（门禁结论、Model Graph/资产摘要、关键报告、
边界声明、版本与哈希）。只读单页 HTML，不依赖 daemon/Python，双击即可浏览；可被 pack.ps1 引用。

用法：
  python tools/export_snapshot.py
  python tools/export_snapshot.py --out dist/snapshot
"""
from __future__ import annotations

import argparse
import hashlib
import html
import json
import os
import re
import shutil
import subprocess
import sys
from datetime import datetime
from pathlib import Path

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
WEIGHT_EXT = (".glb", ".gltf", ".obj", ".stl", ".step", ".zip", ".mp4", ".mov", ".glb")


def read_json(path: str):
    try:
        with open(path, "r", encoding="utf-8") as f:
            return json.load(f)
    except (OSError, ValueError):
        return None


def read_text(path: str) -> str:
    try:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            return f.read()
    except OSError:
        return ""


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def git_info() -> dict:
    def run(args):
        try:
            p = subprocess.run(args, cwd=ROOT, capture_output=True)
            return p.stdout.decode("utf-8", "replace").strip()
        except OSError:
            return ""
    return {
        "commit": run(["git", "rev-parse", "--short", "HEAD"]) or "unknown",
        "branch": run(["git", "rev-parse", "--abbrev-ref", "HEAD"]) or "unknown",
        "dirty": bool(run(["git", "status", "--porcelain"])),
    }


def version() -> str:
    cargo = read_text(os.path.join(ROOT, "yuheng-daemon", "Cargo.toml"))
    m = re.search(r'(?m)^version\s*=\s*"([^"]+)"', cargo)
    return m.group(1) if m else "unknown"


def find_reports() -> list[dict]:
    """只读当前工作区 deliverables/*/chain_report.json；不再回退 fixtures 演示样件。"""
    out = []
    seen = set()
    base = os.path.join(ROOT, "deliverables")
    if not os.path.isdir(base):
        return out
    for ent in sorted(os.listdir(base)):
        d = os.path.join(base, ent)
        rep = os.path.join(d, "chain_report.json")
        if os.path.isfile(rep) and rep not in seen:
            seen.add(rep)
            data = read_json(rep)
            if isinstance(data, dict):
                out.append({"dir": os.path.relpath(d, ROOT).replace("\\", "/"), "data": data, "path": rep})
    return out


def find_sim_dir() -> str | None:
    """遍历当前工作区 output/*/docs/sim，按报告最新修改时间倒序；不再直连 drone-full。"""
    base = os.path.join(ROOT, "output")
    if not os.path.isdir(base):
        return None
    cands = []
    for ent in os.listdir(base):
        cand = os.path.join(base, ent, "docs", "sim")
        if not os.path.isdir(cand):
            continue
        newest = 0.0
        has_json = False
        try:
            for fn in os.listdir(cand):
                if not fn.endswith(".json"):
                    continue
                fp = os.path.join(cand, fn)
                if not os.path.isfile(fp):
                    continue
                has_json = True
                try:
                    newest = max(newest, os.path.getmtime(fp))
                except OSError:
                    pass
        except OSError:
            continue
        if has_json:
            cands.append((newest, ent, cand))
    if not cands:
        return None
    cands.sort(key=lambda x: (-x[0], x[1]))
    return cands[0][2]


def esc(s) -> str:
    return html.escape(str(s), quote=True)


FW_VERDICTS = {"pass", "fail", "blocked", "cancelled", "timed_out"}
FW_MODES = {"visual", "simulate", "flash"}


def _fw_short_hash(value) -> str:
    raw = str(value or "").strip()
    if not raw:
        return "—"
    return raw if len(raw) <= 18 else raw[:12] + "…" + raw[-4:]


def _fw_error_code(value, fallback=None):
    if isinstance(value, dict):
        value = value.get("code")
    if isinstance(value, str) and re.fullmatch(r"[A-Z][A-Z0-9_]{1,63}", value.strip()):
        return value.strip()
    return fallback


def _fw_safe_report_path(fwlab: Path, value) -> Path | None:
    """独立实现的路径 containment；拒绝绝对路径、盘符、.. 与符号链接逃逸。"""
    if not isinstance(value, str) or not value.strip() or "\x00" in value:
        return None
    normalized = value.replace("\\", "/")
    if normalized.startswith("/") or re.match(r"^[A-Za-z]:", normalized):
        return None
    if any(part == ".." for part in normalized.split("/")):
        return None
    root = fwlab.resolve(strict=False)
    candidate = (fwlab / Path(*normalized.split("/"))).resolve(strict=False)
    try:
        candidate.relative_to(root)
    except ValueError:
        return None
    return candidate


def _fw_report_basic(report: dict) -> dict:
    try:
        if ROOT not in sys.path:
            sys.path.insert(0, ROOT)
        from chain.fwlab import report as fw_report  # type: ignore
        return fw_report.evaluate_report_g7_basic(report)
    except (ImportError, ModuleNotFoundError, OSError):
        # 仅在脚本脱离 chain/fwlab 独立运行时使用同一组最小必要条件；
        # 正常仓库/发布包始终调用公共函数，避免规则漂移。
        return {"eligible": False, "status": "verifier_unavailable",
                "reason": "公共 G7 判定不可用", "code": "FW_VERIFIER_UNAVAILABLE"}


def _fw_archive_verify(fwlab: Path, target_id: str, firmware_root: Path, project_root: Path):
    """返回 (ok, verification, codes, source_current)；缺依赖时不假称归档通过。"""
    try:
        if ROOT not in sys.path:
            sys.path.insert(0, ROOT)
        from chain.fwlab import report as fw_report  # type: ignore
    except (ImportError, ModuleNotFoundError, OSError):
        return None, "hash_only", [], None
    try:
        result = fw_report.verify_latest(
            fwlab, target_id, project_root, firmware_root,
            validation_mode="archive", require_current_source=False,
        )
    except Exception as exc:  # 导出不能被单个损坏证据打断，但也不能宣称复验通过。
        return False, "archive_error", [type(exc).__name__], None
    codes = []
    for item in result.violations[:12]:
        match = re.search(r"FW_[A-Z0-9_]+", str(item))
        code = match.group(0) if match else "FW_ARCHIVE_VIOLATION"
        if code not in codes:
            codes.append(code)
    return bool(result.ok), "archive_pass" if result.ok else "archive_failed", codes, result.source_current


def _fw_empty_summary() -> dict:
    return {
        "status": "not_run", "target": "", "mode": "", "verdict": "not_run",
        "source": "", "image_short": "—", "generated_at": None,
        "error_code": None, "real_flash": "not_executed",
        "hardware_boot": "not_verified", "g7_eligible": False,
        "g7_status": "not_run", "g7_reason": "未运行或没有可回读的报告",
        "g7_report_claim": False, "source_current": None,
        "report_hash_valid": None, "targets": [],
        "logs_included": False, "paths_included": False,
        "full_paths_included": False, "relative_source_included": False,
        "peripherals_covered": False,
        "note": "未找到 latest.json / 完整报告；未运行或离线无报告。",
    }


def collect_firmware(project_root: str | os.PathLike[str] | None = None) -> dict:
    """收集脱敏固件证据。

    latest.verdict 只是索引，绝不单独作为通过依据。每条记录必须有存在的
    report.json 且原始字节 SHA-256 与 latest.report_sha256 相同。归档复验
    可用时，G7 资格还必须通过 verify_latest(archive)。
    """
    root = Path(project_root or ROOT).resolve(strict=False)
    candidates: list[tuple[Path, str]] = []
    work = root / "work"
    if work.is_dir():
        for latest in sorted(work.glob("*/firmware/fwlab/latest.json")):
            candidates.append((latest, "work"))
    deliverables = root / "deliverables"
    if deliverables.is_dir():
        for latest in sorted(deliverables.glob("*/firmware/fwlab/latest.json")):
            candidates.append((latest, "package"))
    fixtures = root / "fixtures" / "demo" / "deliverables"
    if fixtures.is_dir():
        for latest in sorted(fixtures.glob("*/firmware/fwlab/latest.json")):
            candidates.append((latest, "package"))

    rows = []
    seen = set()
    for latest_path, source_kind in candidates:
        fwlab = latest_path.parent
        try:
            source_rel = fwlab.relative_to(root).as_posix()
        except ValueError:
            source_rel = fwlab.name
        latest = read_json(str(latest_path))
        if not isinstance(latest, dict) or not isinstance(latest.get("targets"), dict):
            rows.append({
                "target": "unknown", "role": "unknown", "mode": "", "verdict": "invalid",
                "status": "invalid", "source": source_rel, "source_kind": source_kind,
                "image_short": "—", "generated_at": None,
                "error_code": "FW_LATEST_INVALID", "real_flash": "not_executed",
                "hardware_boot": "not_verified", "g7_eligible": False,
                "report_hash_valid": False, "archive_verified": None,
                "verification": "latest_invalid", "not_covered": [],
            })
            continue
        for target_id, summary in sorted(latest["targets"].items()):
            if not isinstance(target_id, str) or not re.fullmatch(r"[a-z0-9][a-z0-9-]{1,63}", target_id):
                continue
            # work 优先于交付包；同一 target 不允许用旧包掩盖当前工作区异常。
            if target_id in seen:
                continue
            seen.add(target_id)
            summary = summary if isinstance(summary, dict) else {}
            generated_at = summary.get("generated_at") if isinstance(summary.get("generated_at"), str) else None
            image_hint = summary.get("image_set_sha256")
            if not image_hint and isinstance(summary.get("image"), dict):
                image_hint = summary["image"].get("sha256")
            base = {
                "target": target_id, "role": "unknown",
                "mode": summary.get("mode") if summary.get("mode") in FW_MODES else "",
                "source": source_rel, "source_kind": source_kind,
                "image_short": _fw_short_hash(image_hint), "generated_at": generated_at,
                "report_hash_valid": False, "archive_verified": None,
                "g7_eligible": False, "g7_status": "not_verified",
                "g7_reason": "尚未完成报告级与源码归档复验",
                "g7_report_claim": False, "source_current": None,
                "logs_included": False, "paths_included": True,
                "full_paths_included": False, "relative_source_included": True,
            }
            report_path = _fw_safe_report_path(fwlab, summary.get("report_path"))
            if report_path is None or not report_path.is_file():
                base.update({
                    "verdict": "invalid", "status": "invalid",
                    "error_code": "FW_REPORT_MISSING", "real_flash": "not_executed",
                    "hardware_boot": "not_verified", "verification": "report_missing",
                    "not_covered": [],
                })
                rows.append(base)
                continue
            try:
                actual_hash = sha256_file(str(report_path))
            except OSError:
                actual_hash = ""
            expected_hash = summary.get("report_sha256")
            if not isinstance(expected_hash, str) or expected_hash.lower() != actual_hash:
                base.update({
                    "verdict": "invalid", "status": "invalid",
                    "error_code": "FW_REPORT_HASH_MISMATCH", "real_flash": "not_executed",
                    "hardware_boot": "not_verified", "verification": "hash_mismatch",
                    "not_covered": [],
                })
                rows.append(base)
                continue
            report = read_json(str(report_path))
            if not isinstance(report, dict):
                base.update({
                    "verdict": "invalid", "status": "invalid",
                    "error_code": "FW_REPORT_INVALID", "real_flash": "not_executed",
                    "hardware_boot": "not_verified", "report_hash_valid": True,
                    "verification": "report_parse_failed", "not_covered": [],
                })
                rows.append(base)
                continue
            target_doc = report.get("target") if isinstance(report.get("target"), dict) else {}
            if target_doc.get("id") != target_id:
                base.update({
                    "verdict": "invalid", "status": "invalid",
                    "error_code": "FW_TARGET_MISMATCH", "real_flash": "not_executed",
                    "hardware_boot": "not_verified", "report_hash_valid": True,
                    "verification": "target_mismatch", "not_covered": [],
                })
                rows.append(base)
                continue

            mode = report.get("mode") if report.get("mode") in FW_MODES else base["mode"]
            verdict = report.get("verdict") if report.get("verdict") in FW_VERDICTS else "invalid"
            executed = report.get("executed") is True
            evidence = str(report.get("evidence_level") or "")
            image = report.get("image") if isinstance(report.get("image"), dict) else {}
            image_value = image.get("image_set_sha256")
            if not image_value and isinstance(image.get("images"), list):
                first = next((x for x in image["images"] if isinstance(x, dict) and x.get("sha256")), None)
                image_value = first.get("sha256") if first else None
            if not image_value:
                image_value = image_hint
            if (mode == "simulate" and verdict == "pass") or mode == "flash":
                archive_ok, verification, violation_codes, source_current = _fw_archive_verify(
                    fwlab, target_id, fwlab.parent, root
                )
            else:
                # 非通过报告不具备 G7 候选条件；这不是“归档被篡改”的同义词。
                archive_ok = None
                verification = "not_applicable_nonpass" if verdict != "pass" else "not_applicable_mode"
                violation_codes = []
                source_current = None
            real = report.get("real_flash") if isinstance(report.get("real_flash"), dict) else {}
            boot = report.get("hardware_boot") if isinstance(report.get("hardware_boot"), dict) else {}
            write_claimed = bool(
                mode == "flash" and executed
                and real.get("write_pass") is True and real.get("verify_pass") is True
            )
            # 原始布尔只表示报告的历史声明；完整 archive 复验通过后才能
            # 在快照中显示 passed。source_current=false 可保留历史通过，
            # 但必须标 source_unverified，且绝不能成为当前 G7 资格。
            evidence_integrity_ok = archive_ok is True
            write_verified = bool(write_claimed and evidence_integrity_ok)
            boot_claimed = bool(write_verified and boot.get("pass") is True)
            boot_verified = bool(
                boot_claimed and evidence_integrity_ok
                and (report.get("scope") or {}).get("physical_power_on") is True
                and isinstance(boot.get("markers"), list) and bool(boot.get("markers"))
            )
            source_suffix = "" if source_current is not False else ":source_unverified"
            real_flash = ("passed" + source_suffix) if write_verified else (
                "unverified" if write_claimed else
                "failed" if mode == "flash" and executed and verdict != "pass"
                else "not_executed"
            )
            hardware_boot = ("passed" + source_suffix) if boot_verified else (
                "unverified" if boot_claimed else
                "failed" if mode == "flash" and executed and boot.get("attempted") is True
                and verdict != "pass"
                else "not_verified"
            )
            scope = report.get("scope") if isinstance(report.get("scope"), dict) else {}
            not_covered = [str(x)[:64] for x in scope.get("not_covered", [])[:24]] \
                if isinstance(scope.get("not_covered"), list) else []

            basic = _fw_report_basic(report)
            strict_g7 = bool(basic.get("eligible"))
            source_verified = source_current is True
            if mode != "simulate" or verdict != "pass":
                g7_status = "not_applicable" if mode != "simulate" else basic.get("status", "not_passed")
                g7_reason = basic.get("reason", "非通过报告")
                g7 = False
            elif not strict_g7:
                g7_status = str(basic.get("status") or "report_ineligible")
                g7_reason = str(basic.get("reason") or "不满足 G7 报告级必要条件")
                g7 = False
            elif not source_verified:
                g7_status = "source_unverified"
                g7_reason = "归档复验未成功重算并匹配当前源码集（source_current 不为 true）；历史报告通过不等于当前源码 G7 合格"
                g7 = False
            elif archive_ok is not True:
                g7_status = "archive_unverified"
                g7_reason = "latest/报告/清单/日志/UART 归档完整性复验未通过或不可用"
                g7 = False
            else:
                g7_status = "verified"
                g7_reason = "报告级条件、源码集与归档完整性复验均通过"
                g7 = True
            status = verdict
            error_code = _fw_error_code(report.get("error"))
            if verdict == "pass" and not g7 and mode == "simulate":
                # 仅改变“当前是否可作为 G7 证据”的展示状态，不重写历史 verdict。
                status = "unverified"
                if g7_status == "source_unverified":
                    error_code = error_code or "FW_SOURCE_UNVERIFIED"
                elif g7_status == "support_unverified":
                    error_code = error_code or "FW_TARGET_SUPPORT_UNVERIFIED"
                elif archive_ok is False:
                    error_code = error_code or "FW_ARCHIVE_VERIFY_FAILED"
            if verdict == "invalid":
                error_code = error_code or "FW_REPORT_INVALID"
            if verdict == "blocked" and not error_code:
                error_code = "FW_EXECUTION_BLOCKED"
            base.update({
                "role": target_doc.get("role") if target_doc.get("role") in ("required", "bringup") else "unknown",
                "mode": mode, "verdict": verdict, "status": status,
                "executed": executed, "evidence_level": evidence[:64],
                "image_short": _fw_short_hash(image_value),
                "generated_at": report.get("generated_at") if isinstance(report.get("generated_at"), str) else generated_at,
                "error_code": error_code,
                "real_flash": real_flash, "hardware_boot": hardware_boot,
                "g7_eligible": g7, "g7_status": g7_status, "g7_reason": g7_reason,
                "g7_report_claim": report.get("g7_eligible") is True,
                "source_current": source_current,
                "report_hash_valid": True,
                "archive_verified": archive_ok, "verification": verification,
                "archive_violation_codes": violation_codes,
                "not_covered": not_covered,
                "instruction_sim": (
                    "visual_only" if mode == "visual" else
                    "not_run" if mode != "simulate" else
                    "pass" if verdict == "pass" and executed and evidence == "instruction_simulation" else
                    "blocked" if verdict == "blocked" or not executed else
                    "stopped" if verdict in ("cancelled", "timed_out") else "fail"
                ),
            })
            rows.append(base)

    if not rows:
        return _fw_empty_summary()

    required = [r for r in rows if r.get("role") == "required"]
    selected = required[0] if required else rows[0]
    statuses = {r.get("status") for r in rows}
    if "invalid" in statuses:
        overall = "invalid"
    elif "unverified" in statuses:
        overall = "unverified"
    elif "fail" in statuses:
        overall = "fail"
    elif any(s in ("blocked", "cancelled", "timed_out") for s in statuses):
        overall = "blocked"
    elif all(s == "not_run" for s in statuses):
        overall = "not_run"
    elif all(s == "pass" for s in statuses):
        overall = "pass"
    else:
        overall = "mixed"
    required_for_g7 = required
    result = dict(selected)
    result.update({
        "status": overall,
        "selected_status": selected.get("status"),
        "g7_eligible": bool(required_for_g7) and all(r.get("g7_eligible") for r in required_for_g7),
        "g7_status": "verified" if required_for_g7 and all(r.get("g7_eligible") for r in required_for_g7) else "not_verified",
        "g7_reason": "全部 required target 的报告级条件、源码集与归档复验通过" if required_for_g7 and all(r.get("g7_eligible") for r in required_for_g7) else "至少一个 required target 未通过当前源码/报告完整性复验；详见 targets[].g7_reason",
        "g7_targets": [r["target"] for r in required_for_g7],
        "targets": rows,
        "logs_included": False,
        "paths_included": True,
        "full_paths_included": False,
        "relative_source_included": True,
        "peripherals_covered": False,
        "collected_at": datetime.now().astimezone().isoformat(timespec="seconds"),
        "note": "verdict 保留历史报告结论；g7_eligible 仅在报告级条件、完整归档复验及 source_current=true 同时成立时为 true。无二进制不代表历史报告失败，但复跑需重新构建。",
    })
    return result


def mobile_firmware_payload(firmware: dict) -> dict:
    """生成可在未配对手机端读取的最小 JSON；不含 source/路径/日志/明细。"""
    keep = (
        "target", "role", "mode", "verdict", "status", "instruction_sim",
        "image_short", "generated_at", "error_code", "real_flash",
        "hardware_boot", "g7_eligible", "g7_status", "g7_reason",
        "g7_report_claim", "g7_verified", "source_current",
        "archive_verified", "report_hash_valid",
    )
    rows = [{key: row[key] for key in keep if key in row}
            for row in firmware.get("targets", []) if isinstance(row, dict)]
    selected_id = firmware.get("target")
    selected = next((r for r in rows if r.get("target") == selected_id), rows[0] if rows else {})
    out = {key: selected[key] for key in keep if key in selected}
    out.update({
        "schema": "yuheng/fw-mobile-summary@1",
        "source": "snapshot",
        "targets": rows,
        "logs_included": False,
        "paths_included": False,
        "full_paths_included": False,
        "relative_source_included": False,
        "peripherals_covered": False,
    })
    if not rows and firmware.get("status") in ("not_run", "unavailable", "invalid"):
        out["status"] = firmware["status"]
    return out


def build_html(ctx: dict) -> str:
    rep_rows = []
    for r in ctx["reports"]:
        d = r["data"]
        gates = d.get("gates")
        if isinstance(gates, list):
            gs = gates
        elif isinstance(gates, dict):
            gs = [dict(v, gate=k) if isinstance(v, dict) else {} for k, v in gates.items()]
        else:
            gs = []
        cells = []
        for g in gs:
            gid = g.get("gate") or g.get("id") or "?"
            ok = g.get("pass") is True
            cells.append(
                f'<span class="gate {"ok" if ok else "bad"}">{esc(gid)} '
                f'{"PASS" if ok else "FAIL"}</span>'
            )
        st = d.get("stats") if isinstance(d.get("stats"), dict) else {}
        gap = st.get("spec_gap_open", st.get("spec_gap", "-"))
        rep_rows.append(
            f"<tr><td><code>{esc(r['dir'])}</code></td>"
            f"<td>{esc(d.get('product') or d.get('subject') or d.get('project') or '-')}</td>"
            f"<td>{'PASS' if d.get('pass') is True else 'FAIL'}</td>"
            f"<td>{''.join(cells) or '-'}</td><td>{esc(gap)}</td></tr>"
        )

    sim_cards = []
    for name, title in ctx["sim_reports"]:
        sim_cards.append(f"<li><b>{esc(title)}</b><span>{esc(name)}.json</span></li>")

    asset_rows = []
    for p in ctx["assets"]:
        a = p["data"]
        asset_rows.append(
            f"<tr><td><code>{esc(p['dir'])}</code></td><td>{esc(a.get('name') or p['dir'])}</td>"
            f"<td>{esc(a.get('subject_type') or '-')}</td>"
            f"<td>{esc((a.get('stats') or {}).get('parts', len(a.get('parts') or [])))}</td></tr>"
        )

    fw = ctx["firmware"]
    fw_rows = []
    for row in fw.get("targets") or []:
        archive = row.get("archive_verified")
        archive_text = "通过" if archive is True else "未通过" if archive is False else "未复验"
        codes = ", ".join(row.get("archive_violation_codes") or [])
        g7_text = {
            "verified": "G7 当前源码复验合格",
            "source_unverified": "历史报告通过；当前源码未复验",
            "support_unverified": "G7 未通过：target_support_verified 缺失",
            "archive_unverified": "G7 未通过：归档完整性未复验",
        }.get(row.get("g7_status"), "G7 未通过 / 未验证")
        if row.get("g7_eligible"):
            g7_text = "G7 当前源码复验合格"
        source_text = "源码已重算匹配" if row.get("source_current") is True else "源码未成功重算/匹配" if row.get("source_current") is False else "源码状态未知/未重算"
        fw_rows.append(
            "<tr>"
            f"<td><b>{esc(row.get('target') or '-')}</b><br><span class='sub'>{esc(row.get('role') or '-')}</span></td>"
            f"<td>{esc(row.get('mode') or '未运行')}</td>"
            f"<td><span class='gate {'ok' if row.get('verdict') == 'pass' and row.get('report_hash_valid') else 'bad'}'>历史 {esc(row.get('verdict') or row.get('status') or 'not_run')}</span>"
            f"<br><span class='sub'>{esc(g7_text)}</span></td>"
            f"<td><code class='source'>{esc(row.get('source') or '-')}</code><br><span class='sub'>{esc(source_text)} · 归档{archive_text}</span>"
            + (f"<br><span class='sub'>{esc(codes)}</span>" if codes else "") + "</td>"
            f"<td><code class='hash' title='镜像集/源码集短哈希'>{esc(row.get('image_short') or '—')}</code></td>"
            f"<td>{esc(row.get('generated_at') or '—')}</td>"
            f"<td><code>{esc(row.get('error_code') or '—')}</code></td>"
            f"<td>{esc(row.get('real_flash') or 'not_executed')}</td>"
            f"<td>{esc(row.get('hardware_boot') or 'not_verified')}</td>"
            "</tr>"
        )
    if not fw_rows:
        fw_rows.append("<tr><td colspan='9'>未找到 firmware/fwlab/latest.json 与完整报告：未运行 / 离线无报告。</td></tr>")

    nav = []
    for label, key in ctx["sections"]:
        nav.append(f'<a href="#{key}">{esc(label)}</a>')
    repo_url = "https://github.com/moyuqing-man/yuheng"

    doc = f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1, viewport-fit=cover">
<title>玉衡 YUHENG · 离线演示快照</title>
<style>
:root{{--bg:#0b0c0f;--card:#14161b;--line:#262a33;--fg:#eceef2;--fg2:#b9bfc9;--fg3:#7f8794;--ok:#3ed598;--bad:#ff5a52;--amber:#ffb347;--accent:#6fb7ff}}
*{{box-sizing:border-box}}body{{margin:0;background:var(--bg);color:var(--fg);font:14px/1.75 -apple-system,"Segoe UI","Microsoft YaHei",sans-serif}}
.wrap{{max-width:1080px;margin:0 auto;padding:32px 20px 64px}}
header{{border-bottom:1px solid var(--line);padding-bottom:18px;margin-bottom:18px}}
h1{{margin:0 0 6px;font-size:24px;letter-spacing:.02em}}h2{{font-size:16px;margin:28px 0 10px;color:var(--fg2)}}
.sub{{color:var(--fg3);font-size:12.5px}}.pill{{display:inline-block;padding:2px 9px;border:1px solid var(--line);border-radius:20px;font-size:11.5px;color:var(--fg2);margin:2px 4px 2px 0}}
nav{{display:flex;flex-wrap:wrap;gap:8px;margin:14px 0 0}}nav a{{color:var(--fg2);text-decoration:none;border:1px solid var(--line);padding:4px 10px;border-radius:8px;font-size:12px}}nav a:hover{{color:var(--fg);border-color:var(--accent)}}
section{{background:var(--card);border:1px solid var(--line);border-radius:12px;padding:16px 18px;margin-top:14px}}
table{{width:100%;border-collapse:collapse;font-size:12.5px}}th,td{{text-align:left;padding:7px 8px;border-bottom:1px dashed var(--line);vertical-align:top}}th{{color:var(--fg3);font-weight:500}}
code{{font-family:Consolas,Menlo,monospace;font-size:12px;color:var(--fg2)}}
.gate{{display:inline-block;font:11px Consolas,monospace;padding:2px 7px;border-radius:6px;margin:2px 4px 2px 0;border:1px solid var(--line)}}
.gate.ok{{color:var(--ok);border-color:rgba(62,213,152,.35)}}.gate.bad{{color:var(--bad);border-color:rgba(255,90,82,.4)}}
ul{{margin:6px 0 0;padding-left:18px}}li b{{font-weight:500}}li span{{color:var(--fg3);font-size:11.5px;margin-left:6px}}
.boundary li{{color:var(--fg2);margin:4px 0}}.hash{{word-break:break-all;font-family:Consolas,monospace;font-size:11.5px;color:var(--fg3)}}
.fw-overall{{display:flex;align-items:center;gap:8px;flex-wrap:wrap;margin:8px 0 10px}}.fw-overall b{{font:12px Consolas,monospace;color:var(--amber);overflow-wrap:anywhere}}
.fw-note{{color:var(--fg3);font-size:12px;line-height:1.75;margin:6px 0 10px;overflow-wrap:anywhere}}.source{{overflow-wrap:anywhere;word-break:break-all;color:var(--fg3)}}.sub{{color:var(--fg3);font-size:11px;overflow-wrap:anywhere}}
.fw-grid{{display:grid;grid-template-columns:repeat(3,minmax(0,1fr));gap:8px;margin:10px 0}}.fw-fact{{border:1px solid var(--line);border-radius:8px;padding:8px 10px;min-width:0}}.fw-fact span{{display:block;color:var(--fg3);font-size:11px}}.fw-fact b{{display:block;margin-top:3px;font-size:12px;overflow-wrap:anywhere}}
.fw-tablewrap{{max-width:100%;overflow-x:auto;-webkit-overflow-scrolling:touch}}.fw-tablewrap table{{min-width:880px}}
footer{{margin-top:24px;color:var(--fg3);font-size:11.5px;text-align:center}}
@media(max-width:760px){{.wrap{{padding:20px 12px 48px}}table{{display:block;overflow-x:auto}}.fw-grid{{grid-template-columns:1fr}}.fw-tablewrap table{{min-width:880px}}}}
</style>
</head>
<body>
<div class="wrap">
<header>
  <h1>玉衡 YUHENG · 离线演示快照</h1>
  <div class="sub">只读单页 · 不依赖 daemon / Python · 生成于 {esc(ctx['generated_at'])}</div>
  <div style="margin-top:8px">
    <span class="pill">版本 {esc(ctx['version'])}</span>
    <span class="pill">提交 {esc(ctx['git']['commit'])}（{esc(ctx['git']['branch'])}）</span>
    <span class="pill">{'工作区有未提交改动' if ctx['git']['dirty'] else '工作区干净'}</span>
    <span class="pill">快照哈希 {esc(ctx['snapshot_hash'][:16])}…</span>
    <a class="pill" href="{esc(repo_url)}" target="_blank" rel="noopener" style="text-decoration:none;color:var(--accent)">源码仓库 ↗ github.com/moyuqing-man/yuheng</a>
  </div>
  <nav>{''.join(nav)}</nav>
</header>

<section id="gates">
  <h2>门禁结论</h2>
  <table>
    <tr><th>交付目录</th><th>样件</th><th>总判定</th><th>门禁</th><th>未关闭缺口</th></tr>
    {''.join(rep_rows) or '<tr><td colspan="5">当前工作区暂无门禁报告（deliverables/*/chain_report.json）；请先运行链路或新建/切换工作区。</td></tr>'}
  </table>
</section>

<section id="models">
  <h2>资产与模型摘要（Model Graph / asset.json）</h2>
  <table>
    <tr><th>目录</th><th>名称</th><th>类型</th><th>部位/零件数</th></tr>
    {''.join(asset_rows) or '<tr><td colspan="4">当前工作区暂无 asset.json（deliverables/*/asset.json）；可新建工作区或放入自有资产。</td></tr>'}
  </table>
</section>

<section id="firmware">
  <h2>固件验证证据</h2>
  <div class="fw-overall"><span class="pill">证据状态 {esc(fw.get('status') or 'not_run')}</span><b>G7 当前源码复验：{esc('合格' if fw.get('g7_eligible') else '未通过 / 未验证')}</b><span class="pill">历史 verdict 与 G7 分开显示</span></div>
  <p class="fw-note">{esc(fw.get('g7_reason') or fw.get('note') or '未运行 / 离线无报告；不编造固件结论。')}</p>
  <p class="fw-note">{esc(fw.get('note') or '未运行 / 离线无报告；不编造固件结论。')}</p>
  <div class="fw-grid">
    <div class="fw-fact"><span>指令仿真</span><b>{esc(fw.get('instruction_sim') or 'not_run')}</b></div>
    <div class="fw-fact"><span>target / 镜像短哈希</span><b>{esc(fw.get('target') or '—')} · <code class="hash">{esc(fw.get('image_short') or '—')}</code></b></div>
    <div class="fw-fact"><span>报告时间</span><b>{esc(fw.get('generated_at') or '—')}</b></div>
    <div class="fw-fact"><span>真实烧录</span><b>{esc(fw.get('real_flash') or 'not_executed')}</b></div>
    <div class="fw-fact"><span>实物启动</span><b>{esc(fw.get('hardware_boot') or 'not_verified')}</b></div>
    <div class="fw-fact"><span>未覆盖外设 / 试飞</span><b>未覆盖；不能由仿真或烧录外推</b></div>
  </div>
  <div class="fw-tablewrap"><table>
    <tr><th>target / 角色</th><th>模式</th><th>结论 / G7</th><th>source / 校验</th><th>镜像</th><th>generated_at</th><th>error</th><th>真实烧录</th><th>硬件启动</th></tr>
    {''.join(fw_rows)}
  </table></div>
  <p class="fw-note">visual = 未执行目标指令、未操作硬件；simulate = 真实镜像在模拟器执行，不代表外设/实物；flash = 真实写入与校验，不证明启动。报告哈希一致只证明 latest 指向的文件未被替换；G7 资格还需源码、清单、日志与 scope 的归档复验。</p>
</section>

<section id="reports">
  <h2>关键报告（仿真与试验台）</h2>
  <div class="sub">数据源：<code>{esc(ctx['sim_dir'] or '当前工作区暂无 output/*/docs/sim')}</code>；以下报告均为只读引用摘要，原始 JSON 保留在仓库/交付包中。</div>
  <ul>{''.join(sim_cards) or '<li>当前工作区暂无仿真报告（output/*/docs/sim）；请刷新、切换工作区或运行通用基准生成报告。</li>'}</ul>
</section>

<section id="fixtures">
  <h2>演示数据与自检</h2>
  <ul>
    <li><b>fixtures/demo</b><span>{ctx['fx_count']} 个文件 · {ctx['fx_mb']:.2f} MB</span></li>
    <li><b>技能</b><span>{len(ctx['skills'])} 个（{esc('、'.join(ctx['skills']))}）</span></li>
    <li><b>Rust 测试用例（#[test]）</b><span>{ctx['tests']} 个</span></li>
    <li><b>品牌防回流</b><span>python tools/check_brand.py --tracked → {esc(ctx['brand_status'])}</span></li>
    <li><b>权重守卫</b><span>python tools/check_weights.py → {esc(ctx['weight_status'])}</span></li>
  </ul>
</section>

<section id="boundary" class="boundary">
  <h2>边界声明</h2>
  <ul>
    <li>本快照为<b>只读演示</b>：所有结论来自仓库内真实报告文件，未在此重算物理；页面不联网、不上报。</li>
    <li><b>未打样 / 未实测</b>的项目按原报告 <code>pending</code> / <code>measured=false</code> 为准，不承诺可投产。</li>
    <li>仓库内保留的样件仅作工程方法演示，不是武器系统；已移除的样件不再随快照展示，无数据时显示明确空状态。</li>
    <li>模型 / 语音一律外置，内核零依赖零权重；无模型时界面为只读浏览模式（见 docs/ADR-模型接入.md）。</li>
    <li>完整可交互版本：解压发布包后双击 <code>玉衡.exe</code> 或 <code>start.cmd</code>，访问 http://127.0.0.1:7420/ 。</li>
  </ul>
</section>

<section id="meta">
  <h2>版本与哈希</h2>
  <ul>
    <li><b>内核版本</b><span>{esc(ctx['version'])}</span></li>
    <li><b>Git 提交</b><span>{esc(ctx['git']['commit'])} · {esc(ctx['git']['branch'])}</span></li>
    <li><b>快照内容 sha256</b><span class="hash">{esc(ctx['snapshot_hash'])}</span></li>
    <li><b>源码仓库</b><span><a href="{esc(repo_url)}" target="_blank" rel="noopener" style="color:var(--accent)">{esc(repo_url)}</a></span></li>
  </ul>
</section>

<footer>玉衡 YUHENG · 离线演示快照（PC-40）· 由 tools/export_snapshot.py 生成 · <a href="{esc(repo_url)}" target="_blank" rel="noopener" style="color:var(--accent)">源码仓库</a></footer>
</div>
</body>
</html>
"""
    return doc


def main() -> int:
    if hasattr(sys.stdout, "reconfigure"):
        sys.stdout.reconfigure(encoding="utf-8", errors="replace")
    ap = argparse.ArgumentParser()
    ap.add_argument("--out", default=os.path.join("dist", "snapshot"))
    args = ap.parse_args()
    out_dir = args.out if os.path.isabs(args.out) else os.path.join(ROOT, args.out)
    if os.path.isdir(out_dir):
        shutil.rmtree(out_dir)
    os.makedirs(os.path.join(out_dir, "data"), exist_ok=True)

    reports = find_reports()
    sim_dir = find_sim_dir()
    sim_reports = []
    if sim_dir:
        titles = {
            "bench_report": "公开案例试验台", "rig_report": "风洞台架实测与标定",
            "aero_levels": "气动保真度分级", "cfd_report": "悬停气动",
            "fea_report": "闭式解强度与模态", "fem_report": "二维有限元对照",
            "solid_report": "实体与壁厚自检", "dfm_report": "DFM 与报价",
            "mold_report": "注塑模与脱模", "emc_report": "EMC 屏蔽与腔模",
            "kicad_report": "KiCad 板级", "netcheck_report": "网表连通性",
            "timing_report": "时序预算", "loop_spice_report": "buck 环路",
            "physics": "实时物理参数",
        }
        for fn in sorted(os.listdir(sim_dir)):
            if not fn.endswith(".json"):
                continue
            name = fn[:-5]
            sim_reports.append((name, titles.get(name, name)))

    firmware = collect_firmware(ROOT)

    assets = []
    seen_assets = set()
    base = os.path.join(ROOT, "deliverables")
    if os.path.isdir(base):
        for ent in sorted(os.listdir(base)):
            if ent in seen_assets:
                continue
            p = os.path.join(base, ent, "asset.json")
            if os.path.isfile(p):
                d = read_json(p)
                if isinstance(d, dict):
                    seen_assets.add(ent)
                    assets.append({"dir": os.path.relpath(os.path.dirname(p), ROOT).replace("\\", "/"), "data": d})

    skills = []
    sdir = os.path.join(ROOT, "skills")
    if os.path.isdir(sdir):
        skills = sorted(f[:-5] for f in os.listdir(sdir) if f.endswith(".json") and not f.startswith("_"))

    fx_dir = os.path.join(ROOT, "fixtures", "demo")
    fx_count, fx_bytes = 0, 0
    if os.path.isdir(fx_dir):
        for dp, _, fns in os.walk(fx_dir):
            for fn in fns:
                fx_count += 1
                fx_bytes += os.path.getsize(os.path.join(dp, fn))

    tests = 0
    s_src = os.path.join(ROOT, "yuheng-daemon", "src")
    if os.path.isdir(s_src):
        for dp, _, fns in os.walk(s_src):
            for fn in fns:
                if fn.endswith(".rs"):
                    tests += len(re.findall(r"(?m)^\s*#\[test\]", read_text(os.path.join(dp, fn))))

    # 导出数据副本（只读摘要 JSON，便于评审离线核对）
    data = {
        "version": version(),
        "git": git_info(),
        "gates": [{"dir": r["dir"], "product": r["data"].get("product") or r["data"].get("project"),
                   "pass": r["data"].get("pass"), "gates": r["data"].get("gates")} for r in reports],
        "assets": [{"dir": a["dir"], "name": a["data"].get("name"), "parts": len(a["data"].get("parts") or [])} for a in assets],
        "sim_reports": [n for n, _ in sim_reports],
        "firmware": firmware,
        "empty": {
            "gates": len(reports) == 0,
            "assets": len(assets) == 0,
            "sim_reports": len(sim_reports) == 0,
        },
    }
    with open(os.path.join(out_dir, "data", "snapshot.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)
    # 手机未配对/离线回退只读取这个裁剪后的白名单摘要，不开放完整 snapshot.json。
    with open(os.path.join(out_dir, "data", "firmware-mobile.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(mobile_firmware_payload(firmware), f, ensure_ascii=False, separators=(",", ":"))
    # 附带 README 与 ADR 文本副本
    for src_rel, dst_name in (("README.md", "README.md"), ("docs/ADR-模型接入.md", "ADR-模型接入.md")):
        src = os.path.join(ROOT, src_rel)
        if os.path.isfile(src):
            shutil.copyfile(src, os.path.join(out_dir, "data", dst_name))

    # 状态检查（只读调用脚本，不阻塞导出）
    def check(cmd):
        try:
            p = subprocess.run([sys.executable, *cmd], cwd=ROOT, capture_output=True)
            return "OK" if p.returncode == 0 else "FAIL"
        except OSError:
            return "SKIP"
    brand_status = check([os.path.join("tools", "check_brand.py"), "--tracked"])
    weight_status = check([os.path.join("tools", "check_weights.py")])

    ctx = {
        "generated_at": datetime.now().strftime("%Y-%m-%d %H:%M:%S"),
        "version": data["version"],
        "git": data["git"],
        "reports": reports,
        "sim_dir": os.path.relpath(sim_dir, ROOT).replace("\\", "/") if sim_dir else None,
        "sim_reports": sim_reports,
        "assets": assets,
        "firmware": firmware,
        "skills": skills,
        "fx_count": fx_count,
        "fx_mb": fx_bytes / (1024 * 1024),
        "tests": tests,
        "brand_status": brand_status,
        "weight_status": weight_status,
        "snapshot_hash": "",
        "sections": [
            ("门禁结论", "gates"), ("固件证据", "firmware"), ("资产/模型摘要", "models"), ("关键报告", "reports"),
            ("演示与自检", "fixtures"), ("边界声明", "boundary"), ("版本哈希", "meta"),
        ],
    }
    # 先算内容哈希（不含自身哈希字段）
    body_hash = hashlib.sha256(json.dumps(data, ensure_ascii=False, sort_keys=True).encode("utf-8")
                               + str(ctx["generated_at"]).encode("utf-8")).hexdigest()
    ctx["snapshot_hash"] = body_hash
    page = build_html(ctx)
    index_path = os.path.join(out_dir, "index.html")
    with open(index_path, "w", encoding="utf-8", newline="\n") as f:
        f.write(page)
    # 写 manifest（文件名 + sha256）
    manifest = {"version": data["version"], "git": data["git"], "generated_at": ctx["generated_at"],
                "snapshot_hash": body_hash, "files": {}}
    for dp, _, fns in os.walk(out_dir):
        for fn in fns:
            full = os.path.join(dp, fn)
            r = os.path.relpath(full, out_dir).replace("\\", "/")
            if r == "manifest.json":
                continue
            manifest["files"][r] = {"sha256": sha256_file(full), "bytes": os.path.getsize(full)}
    with open(os.path.join(out_dir, "manifest.json"), "w", encoding="utf-8", newline="\n") as f:
        json.dump(manifest, f, ensure_ascii=False, indent=2)

    total = sum(v["bytes"] for v in manifest["files"].values())
    print(f"[export_snapshot] wrote {os.path.relpath(index_path, ROOT)} "
          f"({len(reports)} gate reports, {len(sim_reports)} sim reports, {len(assets)} assets, {total/1024:.1f} KB)")
    return 0


if __name__ == "__main__":
    sys.exit(main())
