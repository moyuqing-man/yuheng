"""零依赖 SPICE 内核（MNA + Newton + 后向欧拉瞬态 + 复频域 AC）。

为什么不再用「算子」：
  上一版 sim_loop.py 用传递函数手推 buck 环路，结论对模型很敏感，RI 只能按假设值，
  穿越频率只能记 soft。这一版把电路真正写成网表，交给一个最小的 SPICE 内核求解：

  1. 改进节点法（MNA）：节点电压 + 电压源/电感支路电流；
  2. Newton-Raphson：二极管指数模型、开关的分段线性电导；
  3. 瞬态：后向欧拉（BE）伴随模型，支持开关状态逐步切换；
  4. AC：在同一拓扑上做复频域小信号求解（R/L/C/G/E），用于环路增益。

边界（写进报告，别当 ngspice 用）：
  - 器件模型只有 R/L/C/V/I/D/G/E/S，没有 BSIM、没有温度模型、没有噪声分析；
  - 瞬态是定步长 BE，不做 LTE 自适应；开关事件按步长离散，电流峰值有一步误差；
  - 没有 .model 卡与子电路，网表由 Python 构造；
  - 收敛用简单阻尼 + gmin，不保证任意电路收敛。
"""

from __future__ import annotations

import cmath
import math

import numpy as np

VT = 0.025852          # 25 °C 热电压
GMIN = 1e-12


class Circuit:
    def __init__(self, name: str = ""):
        self.name = name
        self.nodes = {"0": 0}
        self.elems = []

    # ---------------------------------------------------------------- 构造
    def node(self, name: str) -> int:
        if name not in self.nodes:
            self.nodes[name] = len(self.nodes)
        return self.nodes[name]

    def R(self, name, a, b, value):
        self.elems.append({"k": "R", "name": name, "a": self.node(a), "b": self.node(b),
                           "v": float(value)})

    def C(self, name, a, b, value, ic=0.0):
        self.elems.append({"k": "C", "name": name, "a": self.node(a), "b": self.node(b),
                           "v": float(value), "ic": float(ic), "vprev": float(ic)})

    def L(self, name, a, b, value, ic=0.0):
        idx = sum(1 for e in self.elems if e["k"] in ("V", "L"))
        self.elems.append({"k": "L", "name": name, "a": self.node(a), "b": self.node(b),
                           "v": float(value), "ic": float(ic), "iprev": float(ic), "idx": idx})

    def V(self, name, a, b, dc=0.0, ac=0.0):
        idx = sum(1 for e in self.elems if e["k"] in ("V", "L"))
        self.elems.append({"k": "V", "name": name, "a": self.node(a), "b": self.node(b),
                           "dc": float(dc), "ac": float(ac), "idx": idx})

    def I(self, name, a, b, dc=0.0, ac=0.0):
        self.elems.append({"k": "I", "name": name, "a": self.node(a), "b": self.node(b),
                           "dc": float(dc), "ac": float(ac)})

    def D(self, name, a, b, Is=1e-9, n=1.05):
        self.elems.append({"k": "D", "name": name, "a": self.node(a), "b": self.node(b),
                           "Is": float(Is), "n": float(n)})

    def DL(self, name, a, b, vf=0.35, ron=0.02):
        """分段线性二极管（瞬态用）：vd>Vf 时 I=(vd−Vf)/Ron，否则 0。"""
        self.elems.append({"k": "DL", "name": name, "a": self.node(a), "b": self.node(b),
                           "vf": float(vf), "ron": float(ron)})

    def G(self, name, op, on, cp, cn, gm):
        self.elems.append({"k": "G", "name": name, "op": self.node(op), "on": self.node(on),
                           "cp": self.node(cp), "cn": self.node(cn), "gm": float(gm)})

    def E(self, name, op, on, cp, cn, gain):
        idx = sum(1 for e in self.elems if e["k"] in ("V", "L", "E"))
        self.elems.append({"k": "E", "name": name, "op": self.node(op), "on": self.node(on),
                           "cp": self.node(cp), "cn": self.node(cn), "gain": float(gain),
                           "idx": idx})

    def S(self, name, a, b, ron=1e-3, roff=1e9, closed=True):
        self.elems.append({"k": "S", "name": name, "a": self.node(a), "b": self.node(b),
                           "ron": float(ron), "roff": float(roff), "closed": bool(closed)})

    def CL(self, name, a, b, ron=1.0, direction="low"):
        """分段线性钳位：direction=low 时 v(a)<v(b) 才导通；high 反之。"""
        self.elems.append({"k": "CL", "name": name, "a": self.node(a), "b": self.node(b),
                           "ron": float(ron), "dir": direction})

    # ---------------------------------------------------------------- 规模
    def size(self):
        n = len(self.nodes) - 1
        branches = sum(1 for e in self.elems if e["k"] in ("V", "L", "E"))
        return n, branches, n + branches

    def find(self, name):
        for e in self.elems:
            if e["name"] == name:
                return e
        raise KeyError(name)

    # ---------------------------------------------------------------- 装配
    def _stamp(self, x, dt=None, freq=None):
        n, nb, N = self.size()
        real = freq is None
        A = np.zeros((N, N), dtype=float if real else complex)
        z = np.zeros(N, dtype=float if real else complex)

        def idx(node):
            return node - 1 if node > 0 else None

        def add(i, j, val):
            if i is not None and j is not None:
                A[i, j] += val
            elif i is not None:
                pass

        def src(i, j, val):
            # 电流源：从 i 流向 j（i/j 可为 0）
            if i is not None:
                z[i] -= val
            if j is not None:
                z[j] += val

        omega = 2 * math.pi * freq if not real else 0.0
        for e in self.elems:
            k = e["k"]
            if k == "R":
                g = 1.0 / max(e["v"], 1e-18)
                a, b = idx(e["a"]), idx(e["b"])
                add(a, a, g); add(b, b, g); add(a, b, -g); add(b, a, -g)
            elif k == "C":
                a, b = idx(e["a"]), idx(e["b"])
                if real:
                    if dt is None:
                        continue
                    g = e["v"] / dt
                    src(a, b, -g * e["vprev"])
                    add(a, a, g); add(b, b, g); add(a, b, -g); add(b, a, -g)
                else:
                    y = 1j * omega * e["v"]
                    add(a, a, y); add(b, b, y); add(a, b, -y); add(b, a, -y)
            elif k == "L":
                a, b, row = idx(e["a"]), idx(e["b"]), n + e["idx"]
                if real:
                    g = 1e9 if dt is None else e["v"] / dt
                    add(a, row, 1.0); add(b, row, -1.0)
                    add(row, a, 1.0); add(row, b, -1.0); add(row, row, -g)
                    if dt is not None:
                        z[row] -= g * e["iprev"]
                else:
                    zc = 1j * omega * e["v"]
                    add(a, row, 1.0); add(b, row, -1.0)
                    add(row, a, 1.0); add(row, b, -1.0); add(row, row, -zc)
            elif k == "V":
                a, b, row = idx(e["a"]), idx(e["b"]), n + e["idx"]
                val = e["dc"] if real else e["ac"]
                add(a, row, 1.0); add(b, row, -1.0)
                add(row, a, 1.0); add(row, b, -1.0)
                z[row] += val
            elif k == "I":
                val = e["dc"] if real else e["ac"]
                src(idx(e["a"]), idx(e["b"]), val)
            elif k == "G":
                op, on, cp, cn = idx(e["op"]), idx(e["on"]), idx(e["cp"]), idx(e["cn"])
                gm = e["gm"]
                add(op, cp, gm); add(op, cn, -gm)
                add(on, cp, -gm); add(on, cn, gm)
            elif k == "E":
                op, on, cp, cn, row = idx(e["op"]), idx(e["on"]), idx(e["cp"]), idx(e["cn"]), n + e["idx"]
                add(op, row, 1.0); add(on, row, -1.0)
                add(row, op, 1.0); add(row, on, -1.0)
                add(row, cp, -e["gain"]); add(row, cn, e["gain"])
            elif k == "CL":
                a, b = idx(e["a"]), idx(e["b"])
                va = x[a] if a is not None else 0.0
                vb = x[b] if b is not None else 0.0
                vd = float(np.real(va - vb))
                on = (vd < 0) if e["dir"] == "low" else (vd > 0)
                if on:
                    g = 1.0 / e["ron"]
                    add(a, a, g); add(b, b, g); add(a, b, -g); add(b, a, -g)
            elif k == "S":
                g = 1.0 / e["ron"] if e["closed"] else 1.0 / e["roff"]
                a, b = idx(e["a"]), idx(e["b"])
                add(a, a, g); add(b, b, g); add(a, b, -g); add(b, a, -g)
            elif k == "DL":
                a, b = idx(e["a"]), idx(e["b"])
                va = x[a] if a is not None else 0.0
                vb = x[b] if b is not None else 0.0
                vd = float(np.real(va - vb))
                if vd > e["vf"]:
                    g = 1.0 / e["ron"]
                    # I = (vd−Vf)/Ron → Ieq = I − g·vd = −Vf/Ron
                    Ieq = -e["vf"] * g
                    add(a, a, g); add(b, b, g); add(a, b, -g); add(b, a, -g)
                    src(a, b, Ieq)
            elif k == "D":
                a, b = idx(e["a"]), idx(e["b"])
                va = x[a] if a is not None else 0.0
                vb = x[b] if b is not None else 0.0
                vd = float(np.real(va - vb))
                vt = e["n"] * VT
                # SPICE 式电压限制：超过 0.8 V 后线性外推，避免 exp 溢出
                vlim = 0.8
                if vd > vlim:
                    ex = math.exp(vlim / vt)
                    Id = e["Is"] * (ex - 1.0) + e["Is"] / vt * ex * (vd - vlim)
                    gd = e["Is"] / vt * ex
                else:
                    ex = math.exp(max(min(vd / vt, 40.0), -40.0))
                    Id = e["Is"] * (ex - 1.0)
                    gd = e["Is"] / vt * ex
                Ieq = Id - gd * vd
                add(a, a, gd); add(b, b, gd); add(a, b, -gd); add(b, a, -gd)
                src(a, b, Ieq)
        for i in range(n):
            A[i, i] += GMIN
        return A, z

    # ---------------------------------------------------------------- 求解
    def dc(self, guess=None, iters=60, tol=1e-9):
        n, nb, N = self.size()
        x = np.zeros(N) if guess is None else np.array(guess, dtype=float)
        for _ in range(iters):
            A, z = self._stamp(x)
            try:
                xn = np.linalg.solve(A, z)
            except np.linalg.LinAlgError:
                return None
            if np.max(np.abs(xn - x)) < tol:
                x = xn
                break
            # 阻尼：二极管强非线性时避免发散
            step = xn - x
            lim = 0.2
            if np.max(np.abs(step)) > lim:
                step = step * (lim / np.max(np.abs(step)))
            x = x + step
        return x

    def ac(self, freq: float, guess=None):
        n, nb, N = self.size()
        A, z = self._stamp(np.zeros(N), freq=freq)
        try:
            return np.linalg.solve(A, z)
        except np.linalg.LinAlgError:
            return None

    def transient(self, tstop, dt, on_step=None, probe=None):
        """定步长后向欧拉瞬态。on_step(t, self) 用来切开关；probe(t, self, x) 采样。"""
        n, nb, N = self.size()
        x = np.zeros(N)
        # 初值：把 C/L 的 ic 写进解向量
        for e in self.elems:
            if e["k"] == "C":
                if e["a"] > 0:
                    x[e["a"] - 1] += e["ic"]
                if e["b"] > 0:
                    x[e["b"] - 1] -= e["ic"]
            elif e["k"] == "L":
                x[n + e["idx"]] = e["iprev"]
        t = 0.0
        steps = int(round(tstop / dt))
        for _ in range(steps):
            if on_step:
                on_step(t, self)
            xg = x
            for _it in range(12):
                A, z = self._stamp(xg, dt=dt)
                try:
                    xn = np.linalg.solve(A, z)
                except np.linalg.LinAlgError:
                    return x, False
                if np.max(np.abs(xn - xg)) < 1e-7:
                    break
                step = xn - xg
                if np.max(np.abs(step)) > 0.2:
                    step = step * (0.2 / np.max(np.abs(step)))
                xg = xg + step
            x = xn
            for e in self.elems:
                if e["k"] == "C":
                    v = (x[e["a"] - 1] if e["a"] > 0 else 0.0) - (x[e["b"] - 1] if e["b"] > 0 else 0.0)
                    e["vprev"] = v
                elif e["k"] == "L":
                    e["iprev"] = x[n + e["idx"]]
            t += dt
            if probe:
                probe(t, self, x)
        return x, True

    def v(self, x, node: str) -> float:
        i = self.nodes[node]
        return 0.0 if i == 0 else float(np.real(x[i - 1]))

    def vc(self, x, node: str) -> complex:
        """AC 解是复数：取复电压，别用 v() 把虚部丢掉。"""
        i = self.nodes[node]
        return 0j if i == 0 else complex(x[i - 1])

    def i(self, x, name: str) -> float:
        n, _nb, _N = self.size()
        e = self.find(name)
        if e["k"] == "L":
            return float(x[n + e["idx"]])
        if e["k"] in ("V", "E"):
            return float(x[n + e["idx"]])
        return float("nan")
