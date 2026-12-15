"""G11 的域插件加载与调度（把「仿真跑什么」从 chain.py 里挪出来）。

背景：G11 原来在 chain.py 里写死了旋翼语义——主报告必须是 `sim_report.json`，
判定必须读 `thrust_weight` / `cfd_rpm` / `arm_f1_hz`，专项脚本清单是四旋翼那一套。
换一个产品（掌上终端、耳机、滑板车）就整段作废，只能另写一条并列链。

这里把「产品域」抽象成一份声明（`domains/<id>.json`）：
  sim.primary  主报告用哪个脚本、产出哪个文件
  sim.extras   本域要跑哪些专项脚本（参数用 {split} {pcb} {nominal} {print} {si} {sim_dir} 占位）
  sim.xcheck   SPICE 交叉验证（可选）
  sim.merge    SIMULATION.md 合并器的口径（主报告名 / 是否要求全模块齐）
  sim.metrics  门禁要暴露哪些指标（点路径，`fmt:` 前缀做字符串模板）

口径不变：插件只决定「跑什么、看什么」，不改变判定强度——hard 项仍然逐条判，
`measured` 仍然只由报告里实测字段给出，插件不会把未实测说成已实测。
"""

from __future__ import annotations

import json
import os

HERE = os.path.dirname(os.path.abspath(__file__))
DOMAIN_DIR = os.path.join(os.path.dirname(HERE), "domains")
DEFAULT_ID = "rotorcraft"

PLACEHOLDERS = ("split", "pcb", "nominal", "print", "si", "sim_dir")


def domain_dir() -> str:
    return DOMAIN_DIR


def load(name: str = "") -> dict:
    """按 id 或绝对路径加载域声明；空字符串回落到 rotorcraft（Atlas-4 默认不变）。"""
    name = (name or "").strip() or DEFAULT_ID
    path = name if os.path.isabs(name) else os.path.join(DOMAIN_DIR, f"{name}.json")
    if not os.path.exists(path):
        raise SystemExit(f"域声明不存在：{path}（可选：{', '.join(available())}）")
    with open(path, "r", encoding="utf-8-sig") as fh:
        dom = json.load(fh)
    dom["_path"] = os.path.abspath(path)
    sim = dom.get("sim") or {}
    if not (sim.get("primary") or {}).get("script"):
        raise SystemExit(f"域声明缺 sim.primary.script：{path}")
    return dom


def available() -> list:
    if not os.path.isdir(DOMAIN_DIR):
        return []
    return sorted(fn[:-5] for fn in os.listdir(DOMAIN_DIR) if fn.endswith(".json"))


def fill(args: list, ctx: dict) -> list:
    """把 {split}/{pcb}/... 占位符替换成实际路径；未知占位符保持原样，便于报错定位。"""
    out = []
    for a in args or []:
        s = str(a)
        for key in PLACEHOLDERS:
            token = "{" + key + "}"
            if token in s:
                s = s.replace(token, str(ctx.get(key) or ""))
        out.append(s)
    return out


def resolve(expr, bundle: dict):
    """点路径取值：`fem.plate.w_fe_mm`、`rig.uncertainty.-1.u95_ct_pct`。

    `fmt:` 前缀做模板替换（`fmt:{dfm.summary.hard_pass}/{dfm.summary.hard_total}`）。
    dict 声明递归解析，值可以是 str 表达式或嵌套 dict；取不到返回 None，不抛异常。
    """
    if isinstance(expr, dict):
        return {k: resolve(v, bundle) for k, v in expr.items()}
    if not isinstance(expr, str):
        return expr
    if expr.startswith("fmt:"):
        tpl = expr[4:]
        out, buf, i = [], "", 0
        while i < len(tpl):
            if tpl[i] == "{":
                j = tpl.find("}", i)
                if j < 0:
                    buf += tpl[i:]
                    break
                if buf:
                    out.append(buf)
                    buf = ""
                key = tpl[i + 1:j]
                val = resolve(key, bundle)
                out.append("None" if val is None else str(val))
                i = j + 1
            else:
                buf += tpl[i]
                i += 1
        if buf:
            out.append(buf)
        return "".join(out)
    cur = bundle
    for part in expr.split("."):
        if isinstance(cur, dict):
            cur = cur.get(part)
        elif isinstance(cur, list):
            try:
                cur = cur[int(part)]
            except (ValueError, IndexError):
                return None
        else:
            return None
        if cur is None:
            return None
    return cur


def build_metrics(decl: dict, bundle: dict) -> dict:
    return {k: resolve(v, bundle) for k, v in (decl or {}).items()}


def run_domain(dom: dict, ctx: dict, run_fn) -> dict:
    """按域声明跑完 G11 的全部脚本，返回主报告 / 专项报告 / 交叉验证。

    run_fn(script_abs, argv) 由调用方注入（chain.py 的 run），避免这里反向依赖编排。
    任何脚本失败都不静默吞掉：用 report 里的 code 交给 G11 汇总，缺文件即空 dict。
    """
    from pc_core import load_json

    sim_dir = ctx["sim_dir"]
    sim = dom.get("sim") or {}
    codes = {}

    def _exec(item: dict) -> dict:
        script = os.path.join(HERE, item["script"])
        r = run_fn(script, fill(item.get("args") or [], ctx))
        codes[item.get("key") or item["script"]] = r.get("code")
        rep = os.path.join(sim_dir, item.get("report") or "")
        return load_json(rep) if item.get("report") and os.path.exists(rep) else {}

    primary = _exec({**(sim.get("primary") or {}), "key": "primary"})
    extra = {}
    for item in sim.get("extras") or []:
        extra[item["key"]] = _exec(item)
    xc = sim.get("xcheck") or {}
    xcheck = _exec({**xc, "key": "xcheck"}) if xc else {}
    ex_sum = {k: (v.get("summary") or {}) for k, v in extra.items()}

    merge = sim.get("merge") or {}
    merge_code = 0
    if merge.get("script"):
        mg_args = ["--sim-dir", sim_dir, "--out", sim_dir]
        if merge.get("primary"):
            mg_args += ["--primary", merge["primary"]]
        # 主报告若自己带 Markdown（例如 handheld 的 SIM_LUMA.md），合并时直接引用，避免重排
        prim_md = (sim.get("primary") or {}).get("md")
        if prim_md:
            mg_args += ["--primary-md", prim_md]
        if merge.get("require_all"):
            mg_args += ["--require-all"]
        if merge.get("title"):
            mg_args += ["--title", merge["title"]]
        merge_code = run_fn(os.path.join(HERE, merge["script"]), mg_args).get("code", 1)

    return {"primary": primary, "extra": extra, "ex_sum": ex_sum,
            "xcheck": xcheck, "merge_code": merge_code, "codes": codes}
