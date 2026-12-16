"""spec-infer 共享库：读写、哈希、树操作、schema 校验。

只依赖标准库；Pillow / numpy 缺失时相关能力降级，不影响主链。
"""

from __future__ import annotations

import hashlib
import json
import os
import re
import sys
from datetime import datetime, timezone

SCHEMA_VERSION = "1.0"
ID_RE = re.compile(r"^[A-Z]{2,4}-\d{2,4}$")
KINDS = {"module", "requirement", "flow", "data", "task", "acceptance", "note",
         # 硬件产品扩展（impl-spec）：外观 / 结构 / 电气 / 固件 / 制造 / 测试 / 交付
         "appearance", "structure", "electrical", "firmware", "manufacturing", "test", "delivery",
         # 整体先行（PC-08）：学科评估节点
         "discipline"}
STATUSES = {"confirmed", "inferred", "gap", "removed"}
# 整体先行 phase（PC-08）：whole(L1 整体形态/学科评估) → layout(L3 总布局) → module(L4) → part(L5)
PHASES = {"whole", "layout", "module", "part"}
DISCIPLINE_CATEGORIES = {"aero", "ergo", "thermal", "structural", "stability", "safety",
                         "regulatory", "electrical", "manufacturing"}
TRUTH_LEVELS = {"closed_form", "numerical", "measured"}
INFERENCES = {"symmetric", "mechanism", "anatomy", "continuation", "none", "",
              # 视觉推断扩展：单一视角照片里没画到的部位，按视图先验补出
              "front_view", "side_view", "top_view", "occlusion", "symmetry_mirror"}
EVIDENCE_KINDS = {"frame", "image", "text", "url"}


def utf8_stdout() -> None:
    for stream in (sys.stdout, sys.stderr):
        try:
            stream.reconfigure(encoding="utf-8")
        except Exception:
            pass


def now_iso() -> str:
    return datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")


def ensure_dir(path: str) -> str:
    if path:
        os.makedirs(path, exist_ok=True)
    return path


def load_json(path: str):
    with open(path, "r", encoding="utf-8-sig") as f:
        return json.load(f)


def save_json(path: str, data) -> None:
    ensure_dir(os.path.dirname(os.path.abspath(path)) or ".")
    with open(path, "w", encoding="utf-8") as f:
        json.dump(data, f, ensure_ascii=False, indent=2)
        f.write("\n")


def sha256_file(path: str) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def sha256_json(data) -> str:
    raw = json.dumps(data, ensure_ascii=False, sort_keys=True, separators=(",", ":"))
    return hashlib.sha256(raw.encode("utf-8")).hexdigest()


# --------------------------------------------------------------------- 树操作


def all_nodes(spec: dict) -> list:
    return list(spec.get("nodes") or [])


def live_nodes(spec: dict) -> list:
    return [n for n in all_nodes(spec) if n.get("status") != "removed"]


def node_map(spec: dict) -> dict:
    return {n.get("id"): n for n in all_nodes(spec) if n.get("id")}


def children_index(spec: dict) -> dict:
    idx: dict = {}
    for n in live_nodes(spec):
        idx.setdefault(n.get("parent"), []).append(n)
    return idx


def descendants(spec: dict, ids) -> set:
    """返回给定节点集合的全部后代（不含自身）。"""
    idx = children_index(spec)
    out: set = set()
    stack = list(ids)
    while stack:
        cur = stack.pop()
        for child in idx.get(cur, []):
            cid = child.get("id")
            if cid and cid not in out:
                out.add(cid)
                stack.append(cid)
    return out


def ancestors(spec: dict, node_id: str) -> list:
    nm = node_map(spec)
    out = []
    cur = nm.get(node_id, {}).get("parent")
    guard = 0
    while cur and guard < 64:
        parent = nm.get(cur)
        if not parent:
            break
        out.append(cur)
        cur = parent.get("parent")
        guard += 1
    return out


def dependents_of(spec: dict, changed_ids) -> tuple:
    """返回 (直接依赖被改节点的节点, 全部传递下游)。

    边有两类：显式 depends_on，以及父子关系（父改则子受影响）。
    """
    changed = set(changed_ids)
    idx = children_index(spec)
    directly: set = set()
    for n in live_nodes(spec):
        nid = n.get("id")
        if nid in changed:
            continue
        if changed.intersection(n.get("depends_on") or []):
            directly.add(nid)
        if n.get("parent") in changed:
            directly.add(nid)
    directly -= changed

    downstream: set = set(directly)
    frontier = list(directly)
    while frontier:
        cur = frontier.pop()
        for child in idx.get(cur, []):
            cid = child.get("id")
            if cid and cid not in downstream and cid not in changed:
                downstream.add(cid)
                frontier.append(cid)
        for n in live_nodes(spec):
            if n.get("id") in downstream or n.get("id") in changed:
                continue
            if cur in (n.get("depends_on") or []):
                downstream.add(n.get("id"))
                frontier.append(n.get("id"))
    return directly, downstream


def path_of(spec: dict, node_id: str) -> str:
    nm = node_map(spec)
    chain = [node_id] + ancestors(spec, node_id)
    titles = []
    for nid in reversed(chain):
        node = nm.get(nid)
        titles.append(node.get("title") if node else nid)
    return " / ".join([t for t in titles if t])


# --------------------------------------------------------------------- 校验


def node_metric(node: dict):
    """discipline 节点的 metric 可写在 discipline 子对象或节点顶层。"""
    disc = node.get("discipline") if isinstance(node.get("discipline"), dict) else {}
    return disc.get("metric") or node.get("metric")


def _evidence_ok(entry: dict, run_dir: str | None, where: str, errors: list) -> None:
    kind = entry.get("kind")
    ref = entry.get("ref")
    if kind not in EVIDENCE_KINDS:
        errors.append(f"{where}: 证据 kind 非法 {kind!r}")
        return
    if not ref:
        errors.append(f"{where}: 证据缺少 ref")
        return
    if kind in {"frame", "image"} and run_dir:
        candidate = ref if os.path.isabs(ref) else os.path.join(run_dir, ref)
        if not os.path.exists(candidate):
            errors.append(f"{where}: 证据文件不存在 {ref}")


def validate_spec(spec: dict, profile: dict | None = None, run_dir: str | None = None) -> dict:
    errors: list = []
    warnings: list = []

    if not isinstance(spec, dict):
        return {"pass": False, "errors": ["spec 不是对象"], "warnings": [], "stats": {}}

    if spec.get("schema_version") != SCHEMA_VERSION:
        errors.append(f"schema_version 必须为 {SCHEMA_VERSION}，实际 {spec.get('schema_version')!r}")
    if not spec.get("spec_version"):
        errors.append("缺少 spec_version")

    nodes = all_nodes(spec)
    if not nodes:
        errors.append("nodes 为空")

    ids: dict = {}
    for idx, n in enumerate(nodes):
        nid = n.get("id")
        where = f"nodes[{idx}]"
        if not nid:
            errors.append(f"{where}: 缺少 id")
            continue
        where = nid
        if not ID_RE.match(nid):
            errors.append(f"{where}: id 不符合 ^[A-Z]{{2,4}}-\\d{{2,4}}$")
        if nid in ids:
            errors.append(f"{where}: id 重复")
        ids[nid] = n
        if n.get("kind") not in KINDS:
            errors.append(f"{where}: kind 非法 {n.get('kind')!r}")
        if n.get("status") not in STATUSES:
            errors.append(f"{where}: status 非法 {n.get('status')!r}")

    nm = ids
    children = {}
    for nid, n in nm.items():
        parent = n.get("parent")
        if parent:
            if parent not in nm:
                errors.append(f"{nid}: parent {parent} 不存在")
            elif nm[parent].get("status") == "removed":
                errors.append(f"{nid}: parent {parent} 已删除")
            else:
                expect = (nm[parent].get("level") or 0) + 1
                if n.get("level") != expect:
                    errors.append(f"{nid}: level 应为 {expect}（父 {parent}），实际 {n.get('level')}")
        else:
            if n.get("level") != 1:
                errors.append(f"{nid}: 无父节点的 level 必须为 1，实际 {n.get('level')}")
        children.setdefault(n.get("parent"), []).append(nid)

    # 环检测
    for nid in nm:
        seen = set()
        cur = nm[nid].get("parent")
        while cur:
            if cur in seen:
                errors.append(f"{nid}: 父子关系成环")
                break
            seen.add(cur)
            cur = nm.get(cur, {}).get("parent")

    acc_index = {a.get("id"): a for a in spec.get("acceptance") or []}
    if len(acc_index) != len(spec.get("acceptance") or []):
        errors.append("acceptance id 重复")

    for nid, n in nm.items():
        if n.get("status") == "removed":
            continue
        status = n.get("status")
        conf = n.get("confidence")
        if not isinstance(conf, (int, float)) or not (0 <= conf <= 1):
            errors.append(f"{nid}: confidence 必须在 0-1")
        if status == "inferred" and n.get("hypothesis") is not True:
            errors.append(f"{nid}: status=inferred 必须 hypothesis=true")
        if status == "gap":
            if n.get("hypothesis") is not True:
                errors.append(f"{nid}: status=gap 必须 hypothesis=true")
            if isinstance(conf, (int, float)) and conf > 0.4:
                errors.append(f"{nid}: status=gap 的 confidence 不得 > 0.4")
        if status == "confirmed" and n.get("hypothesis") is True:
            warnings.append(f"{nid}: confirmed 却标了 hypothesis=true，检查是否该降为 inferred")
        if n.get("inference") and n.get("inference") not in INFERENCES:
            errors.append(f"{nid}: inference 非法 {n.get('inference')!r}")
        # 整体先行扩展（PC-08）：phase / discipline 字段只增不改旧行为（旧 spec 不写也能过）
        if "phase" in n and n.get("phase") not in PHASES:
            errors.append(f"{nid}: phase 非法 {n.get('phase')!r}（应为 {sorted(PHASES)}）")
        disc = n.get("discipline") if isinstance(n.get("discipline"), dict) else None
        if n.get("kind") == "discipline" or disc is not None:
            d = disc or n
            cat = d.get("category") or n.get("category")
            if cat not in DISCIPLINE_CATEGORIES:
                errors.append(f"{nid}: discipline.category 非法 {cat!r}")
            if not str(d.get("metric") or node_metric(n) or "").strip():
                errors.append(f"{nid}: discipline 缺少 metric")
            if d.get("threshold") is None and n.get("threshold") is None and status != "gap":
                errors.append(f"{nid}: discipline 缺少 threshold（判据阈值）")
            tl = d.get("truth_level") or n.get("truth_level")
            if tl not in TRUTH_LEVELS:
                errors.append(f"{nid}: discipline.truth_level 非法 {tl!r}")
            if "phase" in n and n.get("phase") not in ("whole", "layout"):
                errors.append(f"{nid}: 学科评估 phase 必须是 whole/layout（整体先行），实际 {n.get('phase')!r}")
        if n.get("status") != "removed":
            ev = n.get("evidence") or []
            if not ev and n.get("hypothesis") is not True:
                errors.append(f"{nid}: 无证据且未标 hypothesis（孤儿节点）")
            for entry in ev:
                _evidence_ok(entry, run_dir, nid, errors)

        for dep in n.get("depends_on") or []:
            if dep not in nm:
                errors.append(f"{nid}: depends_on {dep} 不存在")
            elif dep == nid:
                errors.append(f"{nid}: 依赖自身")

        acc = n.get("acceptance") or []
        for aid in acc:
            if aid not in acc_index:
                errors.append(f"{nid}: 引用的验收项 {aid} 不存在")
        is_leaf = not children.get(nid)
        if is_leaf and n.get("kind") not in {"note"} and not acc:
            errors.append(f"{nid}: 叶子节点缺少验收项")

    for aid, a in acc_index.items():
        if not a.get("criterion"):
            errors.append(f"{aid}: 验收项缺少 criterion")
        owner = a.get("node")
        if owner and owner not in nm:
            warnings.append(f"{aid}: 归属节点 {owner} 不存在")
        if not a.get("verify"):
            warnings.append(f"{aid}: 缺少 verify 方式")

    product = spec.get("product") or {}
    if profile:
        for field in profile.get("required_product_fields") or []:
            if not product.get(field):
                errors.append(f"product 缺少 profile 必填字段 {field}")
        for node in nodes:
            if node.get("status") == "removed":
                continue
            for field in profile.get("required_node_fields") or []:
                if field not in node:
                    errors.append(f"{node.get('id')}: 缺少 profile 必填字段 {field}")

    for c in spec.get("conflicts") or []:
        if not c.get("id") or not c.get("note"):
            warnings.append("conflicts 中存在缺 id/note 的条目")

    stats = {
        "nodes": len(nm),
        "live": len([n for n in nm.values() if n.get("status") != "removed"]),
        "confirmed": len([n for n in nm.values() if n.get("status") == "confirmed"]),
        "inferred": len([n for n in nm.values() if n.get("status") == "inferred"]),
        "gap": len([n for n in nm.values() if n.get("status") == "gap"]),
        "acceptance": len(acc_index),
        "conflicts": len(spec.get("conflicts") or []),
        "phases": {ph: len([n for n in nm.values()
                            if n.get("status") != "removed" and n.get("phase") == ph])
                   for ph in PHASES},
        "disciplines": len([n for n in nm.values()
                            if n.get("status") != "removed"
                            and (n.get("kind") == "discipline"
                                 or isinstance(n.get("discipline"), dict))]),
    }
    return {"pass": not errors, "errors": errors, "warnings": warnings, "stats": stats}


def freeze_spec(spec: dict, repo: str, tag: str, cr: str = "", note: str = "",
                validate: bool = True) -> dict:
    """把 spec 冻结成 spec.<tag>.json 并登记 lock。已存在的 tag 一律拒绝。"""
    if validate:
        result = validate_spec(spec)
        if not result["pass"]:
            return {"pass": False, "error": "schema 未通过，拒绝入库", "errors": result["errors"][:8]}

    ensure_dir(repo)
    for sub in ("changes", "diffs", "impact", "patches", "history"):
        ensure_dir(os.path.join(repo, sub))

    target = os.path.join(repo, f"spec.{tag}.json")
    lock_path = os.path.join(repo, "spec.lock")
    lock = load_json(lock_path) if os.path.exists(lock_path) else {"lock_version": "1.0", "versions": []}
    if os.path.exists(target) or any(v.get("tag") == tag for v in lock["versions"]):
        return {"pass": False, "error": f"版本 {tag} 已存在，禁止覆盖"}

    frozen_at = now_iso()
    spec.setdefault("meta", {})
    spec["meta"]["frozen"] = {"tag": tag, "at": frozen_at, "cr": cr or None, "note": note}
    if not spec.get("spec_version") or str(spec["spec_version"]).startswith("v0"):
        spec["spec_version"] = tag
    save_json(target, spec)

    digest = sha256_file(target)
    lock["versions"].append({
        "tag": tag,
        "file": os.path.basename(target),
        "sha256": digest,
        "created_at": frozen_at,
        "cr": cr or None,
        "note": note,
    })
    lock["head"] = tag
    save_json(lock_path, lock)

    head_path = os.path.join(repo, "spec.head.json")
    with open(target, "rb") as src, open(head_path, "wb") as dst:
        dst.write(src.read())

    return {"pass": True, "tag": tag, "file": os.path.abspath(target), "sha256": digest,
            "versions": len(lock["versions"])}


def verify_lock(repo: str) -> dict:
    """校验已冻结版本与 lock 记录是否一致。"""
    lock_path = os.path.join(repo, "spec.lock")
    if not os.path.exists(lock_path):
        return {"pass": False, "errors": ["spec.lock 不存在"]}
    lock = load_json(lock_path)
    errors, checked = [], 0
    for version in lock.get("versions") or []:
        path = os.path.join(repo, version.get("file", ""))
        if not os.path.exists(path):
            errors.append(f"{version.get('tag')}: 文件缺失 {version.get('file')}")
            continue
        actual = sha256_file(path)
        if actual != version.get("sha256"):
            errors.append(f"{version.get('tag')}: hash 被改动（lock {version.get('sha256')[:12]} ≠ 实际 {actual[:12]}）")
        checked += 1
    return {"pass": not errors, "errors": errors, "checked": checked, "head": lock.get("head")}


def load_profile(name_or_path: str) -> dict | None:
    if not name_or_path:
        return None
    if os.path.exists(name_or_path):
        return load_json(name_or_path)
    base = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    candidate = os.path.join(base, "profiles", f"{name_or_path}.json")
    if os.path.exists(candidate):
        return load_json(candidate)
    return None