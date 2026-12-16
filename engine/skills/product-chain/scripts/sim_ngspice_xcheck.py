"""C6：用 ngspice 跑同一网表，与自建 spice_engine 的 PM / 纹波对照。

对照口径（同一拓扑、同一参数、同一后处理）：
  1. AC 环路：R1/R2 分压、EA 跨导 + Ro、Rc/Cc 补偿、Gcs 电流模功率级、Cout+ESR、
     Rload —— 与 sim_loop_spice.ac_loop 一一对应；ngspice 只负责解电路，
     Ridley 采样增益 He(s) 与 margins() 仍用本仓库同一份实现，保证可比。
  2. 瞬态：同一功率级（S1/S2 互补开关、DCR、L1、Cout/ESR、Rload、二极管压降），
     开环按 AC 得到的占空比跑，量稳态纹波峰峰值。

差异要如实写：ngspice 侧瞬态是开环定占空比（未复刻峰值电流环 + 软启动），
因此纹波比的是功率级本身；PM/fc 比的是同一小信号环路。

用法：python sim_ngspice_xcheck.py --loop work/atlas4/sim/loop_spice_report.json \
        --ngspice <ngspice_con.exe> --out work/atlas4/sim/ngspice_xcheck.json
"""

from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
import sys
import tempfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)

DEFAULT_NGSPICE = r"C:\Users\29427\anaconda3\envs\spice\Library\bin\ngspice_con.exe"


def _fmt(v: float) -> str:
    return f"{v:.9g}"


def ac_netlist(p: dict, tmp: str) -> str:
    return f"""* atlas4 buck loop (AC, same elements as sim_loop_spice.ac_loop)
R1 vout fbdiv {_fmt(p['R1'])}
R2 fbdiv 0 {_fmt(p['R2'])}
Vinj fb 0 DC 0 AC 1
Gea comp 0 fb 0 {_fmt(p['gm'])}
Ro comp 0 {_fmt(p['Ro'])}
Rc comp cz {_fmt(p['Rc'])}
Cc cz 0 {_fmt(p['Cc'])}
Gmod 0 vout comp 0 {_fmt(p['Gcs'])}
Rload vout 0 {_fmt(p['Rload'])}
Cout vout x {_fmt(p['Cout'])}
Resr x 0 {_fmt(p['ESR'])}
.ac dec 200 100 2e6
.control
run
set wr_singlescale
wrdata ac.dat v(fbdiv)
.endc
.end
"""


def tr_netlist(p: dict, tmp: str) -> str:
    t = 1.0 / p["fsw"]
    return f"""* atlas4 buck power stage (transient, open-loop at nominal duty)
.param d={_fmt(p['d'])} tsw={_fmt(t)}
V1 vin 0 {_fmt(p['Vin'])}
Vg1 g1 0 PULSE(0 1 0 1n 1n {{d*tsw}} {{tsw}})
Vg2 g2 0 PULSE(0 1 {{d*tsw}} 1n 1n {{(1-d)*tsw}} {{tsw}})
S1 vin lx g1 0 SWM
S2 lx vd g2 0 SWM
Rdcr lx sw {_fmt(p['DCR'])}
L1 sw vout {_fmt(p['L'])}
Vf vd 0 {_fmt(p['Vd'])}
Cout vout x {_fmt(p['Cout'])}
Resr x 0 {_fmt(p['ESR'])}
Rload vout 0 {_fmt(p['Rload'])}
.model SWM SW(Ron={_fmt(p['Rds'])} Roff=1e9 Vt=0.5 Vh=0.1)
.tran 5n 3000u 0 5n
.meas tran vpp pp v(vout) from=2800u to=3000u
.meas tran vavg avg v(vout) from=2800u to=3000u
.meas tran ipp pp i(L1) from=2800u to=3000u
.end
"""


def run_ngspice(exe: str, netlist: str, cwd: str) -> str:
    path = os.path.join(cwd, "net.cir")
    with open(path, "w", encoding="ascii") as fh:
        fh.write(netlist)
    proc = subprocess.run([exe, "-b", "net.cir"], cwd=cwd, capture_output=True,
                          text=True, encoding="utf-8", errors="replace", timeout=900)
    return (proc.stdout or "") + (proc.stderr or "")


def read_ac(path: str) -> list:
    rows = []
    with open(path, "r", encoding="ascii", errors="replace") as fh:
        for line in fh:
            parts = line.split()
            if len(parts) < 3:
                continue
            try:
                f, re_, im = float(parts[0]), float(parts[1]), float(parts[2])
            except ValueError:
                continue
            rows.append((f, re_, im))
    return rows


def margins_with_he(rows, d, fsw):
    """与 sim_loop_spice.margins 同一份口径：乘 He(s) 后再找 fc / PM。"""
    wn = math.pi * fsw
    qp = 1.0 / (math.pi * max(1.0 - d - 0.5, 1e-3))
    out = []
    for f, re_, im in rows:
        if f <= 0:
            continue
        t_avg = -(re_ + 1j * im)      # 自建引擎取 -v(fbdiv)
        s = 1j * 2 * math.pi * f
        he = 1.0 / (1.0 + s / (wn * qp) + (s / wn) ** 2)
        t = t_avg * he
        out.append({"f": f, "mag_db": 20 * math.log10(abs(t) + 1e-30),
                    "phase_deg": math.degrees(math.atan2(t.imag, t.real))})
    for r in out:
        ph = r["phase_deg"]
        while ph > 180:
            ph -= 360
        while ph <= -180:
            ph += 360
        r["phase"] = ph
    fc, pm, f180, gm_db = 0.0, None, 0.0, float("inf")
    for a, b in zip(out, out[1:]):
        if (a["mag_db"] > 0) != (b["mag_db"] > 0):
            k = a["mag_db"] / (a["mag_db"] - b["mag_db"])
            fc = 10 ** (math.log10(a["f"]) + k * (math.log10(b["f"]) - math.log10(a["f"])))
            break
    if fc:
        for a, b in zip(out, out[1:]):
            if a["f"] <= fc <= b["f"]:
                k = (math.log(fc) - math.log(a["f"])) / (math.log(b["f"]) - math.log(a["f"]))
                pm = 180.0 + a["phase"] + k * (b["phase"] - a["phase"])
                break
    for a, b in zip(out, out[1:]):
        if a["phase"] > -180 >= b["phase"]:
            k = (a["phase"] + 180) / (a["phase"] - b["phase"])
            f180 = 10 ** (math.log10(a["f"]) + k * (math.log10(b["f"]) - math.log10(a["f"])))
            gm_db = -(a["mag_db"] + k * (b["mag_db"] - a["mag_db"]))
            break
    return {"fc_hz": fc, "pm_deg": pm, "f180_hz": f180, "gm_db": gm_db, "points": len(out)}


def _meas(text: str, name: str) -> float | None:
    for line in text.splitlines():
        low = line.lower()
        if low.startswith(name.lower()) or f" {name.lower()} " in low:
            for tok in line.replace("=", " ").split():
                try:
                    return float(tok)
                except ValueError:
                    continue
    return None


def main() -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--loop", required=True, help="loop_spice_report.json")
    ap.add_argument("--ngspice", default=DEFAULT_NGSPICE)
    ap.add_argument("--out", required=True)
    args = ap.parse_args()

    rep = json.load(open(args.loop, encoding="utf-8"))
    inp, der = rep["inputs"], rep["derived"]
    p = {
        "Vin": inp["vin_v"], "Vout": inp["vout_v"], "iout": inp["iout_a"],
        "fsw": inp["fsw_hz"], "L": inp["L1_h"], "Cout": inp["Cout_f"],
        "ESR": inp["esr_cout_ohm"], "R1": inp["R1_ohm"], "R2": inp["R2_ohm"],
        "Rc": inp["Rc_ohm"], "Cc": inp["Cc_f"], "gm": inp["gm_ea_s"],
        "Ro": inp["ro_ea_ohm"], "Gcs": inp["g_cs_a_per_v"],
        "Rload": inp["vout_v"] / inp["iout_a"], "d": der["duty"],
        "Vd": inp["vd_v"], "Rds": inp["rds_on_ohm"], "DCR": 0.05,
    }
    if not os.path.exists(args.ngspice):
        out = {"schema": "productchain/ngspice-xcheck@1", "pass": False,
               "status": "blocked", "reason": f"ngspice 不存在：{args.ngspice}",
               "checked_at": __import__("datetime").datetime.now().astimezone().isoformat(
                   timespec="seconds")}
        os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
        json.dump(out, open(args.out, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
        print(json.dumps(out, ensure_ascii=False))
        return 2

    with tempfile.TemporaryDirectory() as td:
        ac_log = run_ngspice(args.ngspice, ac_netlist(p, td), td)
        ac_rows = read_ac(os.path.join(td, "ac.dat"))
        ac_m = margins_with_he(ac_rows, p["d"], p["fsw"])
        tr_log = run_ngspice(args.ngspice, tr_netlist(p, td), td)
        vpp = _meas(tr_log, "vpp")
        vavg = _meas(tr_log, "vavg")
        ipp = _meas(tr_log, "ipp")
        ac_head = ac_log.strip().splitlines()[:3]

    self_pm = der.get("pm_deg")
    self_fc = der.get("fc_hz")
    self_rip = (der.get("transient") or {}).get("ripple_v") or der.get("ripple_v_mv", 0) / 1000
    pm_delta = None if (self_pm is None or ac_m["pm_deg"] is None) else ac_m["pm_deg"] - self_pm
    fc_delta = None if not self_fc else (ac_m["fc_hz"] / self_fc - 1.0) * 100
    rip_delta = None if (self_rip is None or vpp is None) else (vpp / self_rip - 1.0) * 100
    self_dil = der.get("d_il_a")
    dil_delta = None if (self_dil is None or ipp is None) else (ipp / self_dil - 1.0) * 100
    checks = {
        "pm_within_5deg": pm_delta is not None and abs(pm_delta) <= 5.0,
        "fc_within_10pct": fc_delta is not None and abs(fc_delta) <= 10.0,
        "inductor_ripple_within_10pct": dil_delta is not None and abs(dil_delta) <= 10.0,
        # 输出纹波：ngspice 侧是开环定占空比、自建侧是峰值电流闭环且定步长 BE，
        # 差 35% 内视为量级一致；超出就说明功率级参数对不上，必须查
        "output_ripple_within_35pct": rip_delta is not None and abs(rip_delta) <= 35.0,
        "ac_points": ac_m["points"] >= 50,
    }
    out = {
        "schema": "productchain/ngspice-xcheck@1",
        "generated_at": __import__("datetime").datetime.now().astimezone().isoformat(
            timespec="seconds"),
        "tool": os.path.basename(args.ngspice),
        "version_line": ac_head,
        "netlist": {"same_topology": True,
                    "params": {k: v for k, v in p.items()}},
        "ac": {"self_fc_hz": self_fc, "self_pm_deg": self_pm,
               "ngspice_fc_hz": round(ac_m["fc_hz"], 1),
               "ngspice_pm_deg": None if ac_m["pm_deg"] is None else round(ac_m["pm_deg"], 2),
               "self_f180_hz": der.get("f180_hz"), "ngspice_f180_hz": round(ac_m["f180_hz"], 1),
               "delta_pm_deg": None if pm_delta is None else round(pm_delta, 2),
               "delta_fc_pct": None if fc_delta is None else round(fc_delta, 2),
               "points": ac_m["points"]},
        "transient": {"self_ripple_v": self_rip,
                      "ngspice_ripple_v": vpp,
                      "ngspice_vavg_v": vavg,
                      "delta_ripple_pct": None if rip_delta is None else round(rip_delta, 2),
                      "self_d_il_a": self_dil,
                      "ngspice_d_il_a": ipp,
                      "delta_d_il_pct": None if dil_delta is None else round(dil_delta, 2),
                      "analytical_ripple_v": round(
                          (self_dil or 0) * (p["ESR"] + 1.0 / (8 * p["fsw"] * p["Cout"])), 6),
                      "note": ("ngspice 侧为开环定占空比功率级（未复刻峰值电流环/软启动），"
                               "输出纹波差来自控制环与自建引擎的定步长 BE；"
                               "电感纹波电流 ΔIL 与解析值是同口径硬指标")},
        "checks": checks,
        "pass": all(checks.values()),
    }
    os.makedirs(os.path.dirname(os.path.abspath(args.out)), exist_ok=True)
    json.dump(out, open(args.out, "w", encoding="utf-8"), ensure_ascii=False, indent=1)
    print(json.dumps(out, ensure_ascii=False, indent=1)[:1500])
    return 0 if out["pass"] else 1


if __name__ == "__main__":
    sys.exit(main())