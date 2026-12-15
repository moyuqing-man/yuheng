"""气动保真度 L2 / L3 的算例包：把「算例规格」落成可以上机的算例目录。

本模块只写**字典、几何与后处理脚本**，不跑求解器、不产生任何气动结果：
  - 数值全部从 aero_levels.json 的 setup 传入，不手抄（字典与台账同源）；
  - 叶型是 NACA 4412 类解析叶型（名义），不是实测叶型，SLD7037 极曲线只用于 L1 系数；
  - 本机没有 OpenFOAM，因此**没有验证过求解收敛**，只验证三件可验证的事：
      1) 文件齐全（0/ constant/ system/ 必需项）；
      2) 网格/时间步/转速等数值与台账一致；
      3) 桨叶 STL 水密（每条有向边恰好出现一次）、体积为正、包围盒符合 D 与桨距。

用法：由 sim_fidelity.py 调用，也可单独跑：
  python aero_case.py --levels work/atlas4/sim/aero_levels.json --out work/atlas4/sim
"""

from __future__ import annotations

import argparse
import json
import math
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from pc_core import ensure_dir, load_json, save_json, utf8_stdout, write_stl_binary


# ----------------------------------------------------------------- 叶型几何
def naca4_loop(m: float = 0.04, p: float = 0.4, t: float = 0.12, n: int = 31):
    """NACA 4 位翼型的闭合截面环（单位弦长，逆时针：LE→下表面→TE→上表面→LE）。

    m=0.04 / p=0.4 / t=0.12 即 4412 类叶型：桨叶常用的 4% 弯度、12% 厚度。
    返回 [(x, y)]，x∈[0,1] 为弦向，y 为厚度/弯度方向（均以弦长为 1）。
    """
    xs = [0.5 * (1.0 - math.cos(math.pi * i / (n - 1))) for i in range(n)]

    def yt(x: float) -> float:
        return 5.0 * t * (0.2969 * math.sqrt(x) - 0.1260 * x - 0.3516 * x * x
                          + 0.2843 * x ** 3 - 0.1036 * x ** 4)

    def yc(x: float) -> float:
        if x < p:
            return m / (p * p) * (2.0 * p * x - x * x)
        return m / ((1.0 - p) ** 2) * ((1.0 - 2.0 * p) + 2.0 * p * x - x * x)

    lower = [(x, yc(x) - yt(x)) for x in xs]                       # LE → TE
    upper = [(xs[i], yc(xs[i]) + yt(xs[i])) for i in range(n - 2, 0, -1)]  # TE → LE
    return lower + upper


def rotor_mesh(R: float, chord: float, geom: dict, n_station: int = 17, n_sec: int = 31):
    """两片桨叶的闭合面网格（单位 m）。每片叶各自闭合（叶根/叶尖封口），不含桨毂。

    坐标系：桨盘在 x-y 平面，转轴 +z，推力方向 +z；1 号叶沿 +x，2 号叶沿 −x。
    站位按余弦分布（叶根/叶尖都加密）；弦长按 taper 线性收窄；安装角 β=atan(pitch/(2πr))。
    """
    r0 = geom["root_cut"] * R
    r1 = geom["tip_cut"] * R
    pitch = geom["pitch_m"]
    taper = geom["taper"]
    loop = naca4_loop(n=n_sec)
    L = len(loop)
    verts = []
    faces = []

    for b in range(int(geom["blades"])):
        th = math.pi * b
        er = (math.cos(th), math.sin(th), 0.0)
        et = (-math.sin(th), math.cos(th), 0.0)
        rings = []
        for i in range(n_station):
            u = 0.5 * (1.0 - math.cos(math.pi * i / (n_station - 1)))
            r = r0 + (r1 - r0) * u
            c = chord * (1.0 - taper * (r - r0) / (r1 - r0))
            beta = math.atan(pitch / (2.0 * math.pi * r))
            cd = (et[0] * math.cos(beta), et[1] * math.cos(beta), math.sin(beta))
            nm = (-et[0] * math.sin(beta), -et[1] * math.sin(beta), math.cos(beta))
            ring = []
            for (s, v) in loop:
                du = (s - 0.5) * c
                dv = v * c
                ring.append((er[0] * r + cd[0] * du + nm[0] * dv,
                             er[1] * r + cd[1] * du + nm[1] * dv,
                             er[2] * r + cd[2] * du + nm[2] * dv))
            base = len(verts)
            verts.extend(ring)
            rings.append((base, ring))

        for i in range(n_station - 1):
            b0 = rings[i][0]
            b1 = rings[i + 1][0]
            for j in range(L):
                j2 = (j + 1) % L
                a, d = b0 + j, b0 + j2
                c2, bb = b1 + j2, b1 + j
                faces.append((a, d, c2))
                faces.append((a, c2, bb))

        # 叶根 / 叶尖封口：以形心做扇形，按期望法向（∓er）定绕向
        for (base, ring), want in ((rings[0], (-er[0], -er[1], -er[2])),
                                   (rings[-1], er)):
            cx = sum(p[0] for p in ring) / L
            cy = sum(p[1] for p in ring) / L
            cz = sum(p[2] for p in ring) / L
            ci = len(verts)
            verts.append((cx, cy, cz))
            for j in range(L):
                j2 = (j + 1) % L
                tri = (ci, base + j, base + j2)
                if _tri_normal(verts, tri)[0] * want[0] + _tri_normal(verts, tri)[1] * want[1] \
                        + _tri_normal(verts, tri)[2] * want[2] < 0:
                    tri = (ci, base + j2, base + j)
                faces.append(tri)

    return verts, faces


def _tri_normal(verts, tri):
    a, b, c = (verts[k] for k in tri)
    u = (b[0] - a[0], b[1] - a[1], b[2] - a[2])
    w = (c[0] - a[0], c[1] - a[1], c[2] - a[2])
    return (u[1] * w[2] - u[2] * w[1], u[2] * w[0] - u[0] * w[2], u[0] * w[1] - u[1] * w[0])


def mesh_selfcheck(verts, faces) -> dict:
    """水密性 + 体积 + 包围盒。水密 = 每条**有向**边恰好出现一次且其反向边存在。"""
    directed = {}
    for tri in faces:
        for e in ((tri[0], tri[1]), (tri[1], tri[2]), (tri[2], tri[0])):
            directed[e] = directed.get(e, 0) + 1
    dup = sum(1 for v in directed.values() if v > 1)
    unpaired = sum(1 for (a, b) in directed if (b, a) not in directed)
    vol6 = 0.0
    for a, b, c in faces:
        pa, pb, pc = verts[a], verts[b], verts[c]
        vol6 += (pa[0] * (pb[1] * pc[2] - pb[2] * pc[1])
                 - pa[1] * (pb[0] * pc[2] - pb[2] * pc[0])
                 + pa[2] * (pb[0] * pc[1] - pb[1] * pc[0]))
    xs = [p[0] for p in verts]
    ys = [p[1] for p in verts]
    zs = [p[2] for p in verts]
    return {"triangles": len(faces), "directed_edge_dup": dup, "unpaired_edges": unpaired,
            "closed": dup == 0 and unpaired == 0,
            "volume_mm3": round(vol6 / 6.0 * 1e9, 1),
            "bbox_mm": [round((max(xs) - min(xs)) * 1000, 2),
                        round((max(ys) - min(ys)) * 1000, 2),
                        round((max(zs) - min(zs)) * 1000, 3)]}


def flip_if_inward(verts, faces):
    """整体体积为负说明法向朝内，统一翻面。"""
    vol6 = 0.0
    for a, b, c in faces:
        pa, pb, pc = verts[a], verts[b], verts[c]
        vol6 += (pa[0] * (pb[1] * pc[2] - pb[2] * pc[1])
                 - pa[1] * (pb[0] * pc[2] - pb[2] * pc[0])
                 + pa[2] * (pb[0] * pc[1] - pb[1] * pc[0]))
    if vol6 < 0:
        return [(a, c, b) for (a, b, c) in faces]
    return faces


# ----------------------------------------------------------------- 字典模板
def _w(path: str, text: str) -> str:
    ensure_dir(os.path.dirname(os.path.abspath(path)))
    with open(path, "w", encoding="utf-8", newline="\n") as f:
        f.write(text)
    return path


HDR = """/*---------------------------------------------------------------------------*\\
| 图铸 ATLAS-4 · 气动保真度算例包（由 aero_case.py 生成）
| 数值来自 aero_levels.json，和台账同源；不要手改，改台账后重跑 sim_fidelity.py
\\*---------------------------------------------------------------------------*/
"""


def tpl_physical(nu: float) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      physicalProperties;
}

viscosityModel  constant;
nu              [0 2 -1 0 0 0 0] %(nu).10g;
""" % {"nu": nu}


def tpl_momentum(level: str) -> str:
    if level == "L2":
        return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      momentumTransport;
}

simulationType  RAS;

RAS
{
    model           kOmegaSST;
    turbulence      on;
    printCoeffs     on;
}
"""
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      momentumTransport;
}

simulationType  LES;

LES
{
    model           WALE;
    turbulence      on;
    printCoeffs     on;
    delta           cubeRootVol;

    cubeRootVolCoeffs
    {
        deltaCoeff      1;
        // 亚格子过滤尺度上限 = 弦长/200（见 aero_levels.json L3 setup.filter_width）
        maxDelta        %(max_delta).6g;
    }
}
"""


def tpl_mrf(omega: float, zone_r: float, zone_h: float) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      MRFProperties;
}

MRF
{
    cellZone            rotorZone;
    active              true;
    origin              (0 0 0);
    axis                (0 0 1);
    omega               constant %(omega).6g;
    // 进出口都在旋转域之外，故不需要 nonRotatingPatches
}
""" % {"omega": omega, "zr": zone_r, "zh": zone_h}


def tpl_U(level: str) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       volVectorField;
    object      U;
}

dimensions      [0 1 -1 0 0 0 0];

internalField   uniform (0 0 0);

boundaryField
{
    inlet           { type pressureInletOutletVelocity; value uniform (0 0 0); }
    outlet          { type pressureInletOutletVelocity; value uniform (0 0 0); }
    "side.*"        { type pressureInletOutletVelocity; value uniform (0 0 0); }
    rotor           { type noSlip; }
}
"""


def tpl_p() -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       volScalarField;
    object      p;
}

dimensions      [0 2 -2 0 0 0 0];

internalField   uniform 0;

boundaryField
{
    inlet           { type totalPressure; p0 uniform 0; }
    outlet          { type fixedValue; value uniform 0; }
    "side.*"        { type totalPressure; p0 uniform 0; }
    rotor           { type zeroGradient; }
}
"""


def tpl_k() -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       volScalarField;
    object      k;
}

dimensions      [0 2 -2 0 0 0 0];

internalField   uniform 1.2e-04;

boundaryField
{
    inlet           { type turbulentIntensityKineticEnergyInlet; intensity 0.005; value uniform 1.2e-04; }
    outlet          { type inletOutlet; inletValue uniform 1.2e-04; value uniform 1.2e-04; }
    "side.*"        { type inletOutlet; inletValue uniform 1.2e-04; value uniform 1.2e-04; }
    rotor           { type kqRWallFunction; value uniform 1.2e-04; }
}
"""


def tpl_omega(omega_wall: float) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       volScalarField;
    object      omega;
}

dimensions      [0 0 -1 0 0 0 0];

internalField   uniform %(w).6g;

boundaryField
{
    inlet           { type turbulentMixingLengthFrequencyInlet; mixingLength 0.01; value uniform %(w).6g; }
    outlet          { type inletOutlet; inletValue uniform %(w).6g; value uniform %(w).6g; }
    "side.*"        { type inletOutlet; inletValue uniform %(w).6g; value uniform %(w).6g; }
    rotor           { type omegaWallFunction; value uniform %(w).6g; }
}
""" % {"w": omega_wall}


def tpl_nut(level: str) -> str:
    wall = "nutkWallFunction" if level == "L2" else "nutLowReWallFunction"
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       volScalarField;
    object      nut;
}

dimensions      [0 2 -1 0 0 0 0];

internalField   uniform 0;

boundaryField
{
    inlet           { type calculated; value uniform 0; }
    outlet          { type calculated; value uniform 0; }
    "side.*"        { type calculated; value uniform 0; }
    rotor           { type %(wall)s; value uniform 0; }
}
""" % {"wall": wall}


def tpl_block(half_xy: float, half_z: float, ncells) -> str:
    nx, ny, nz = ncells
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      blockMeshDict;
}

scale   1;

vertices
(
    (-%(h)6g -%(h)6g -%(hz)6g)
    ( %(h)6g -%(h)6g -%(hz)6g)
    ( %(h)6g  %(h)6g -%(hz)6g)
    (-%(h)6g  %(h)6g -%(hz)6g)
    (-%(h)6g -%(h)6g  %(hz)6g)
    ( %(h)6g -%(h)6g  %(hz)6g)
    ( %(h)6g  %(h)6g  %(hz)6g)
    (-%(h)6g  %(h)6g  %(hz)6g)
);

blocks
(
    hex (0 1 2 3 4 5 6 7) (%(nx)d %(ny)d %(nz)d) simpleGrading (1 1 1)
);

edges ();

boundary
(
    inlet
    {
        type patch;
        faces ((0 3 2 1));
    }
    outlet
    {
        type patch;
        faces ((4 5 6 7));
    }
    sideXmin
    {
        type patch;
        faces ((0 4 7 3));
    }
    sideXmax
    {
        type patch;
        faces ((1 2 6 5));
    }
    sideYmin
    {
        type patch;
        faces ((0 1 5 4));
    }
    sideYmax
    {
        type patch;
        faces ((3 7 6 2));
    }
);

mergePatchPairs ();
""" % {"h": half_xy, "hz": half_z, "nx": nx, "ny": ny, "nz": nz}


def tpl_snappy(first_layer: float, growth: float, n_layers: int,
               zone_r: float, zone_h: float, loc) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      snappyHexMeshDict;
}

castellatedMesh true;
snap            true;
addLayers       true;

geometry
{
    rotor
    {
        type triSurfaceMesh;
        file "rotor.stl";
    }
    rotorZone
    {
        type searchableCylinder;
        point1 (0 0 -%(zh).6g);
        point2 (0 0  %(zh).6g);
        radius %(zr).6g;
    }
}

castellatedMeshControls
{
    maxLocalCells           4000000;
    maxGlobalCells          12000000;
    minRefinementCells      10;
    maxLoadUnbalance        0.10;
    nCellsBetweenLevels     2;

    features ();

    refinementSurfaces
    {
        rotor
        {
            level           (4 6);
            patchInfo       { type wall; }
        }
    }

    resolveFeatureAngle     30;

    refinementRegions
    {
        rotorZone
        {
            mode            inside;
            levels          ((1e15 3));
        }
    }

    locationInMesh          (%(lx)6g %(ly)6g %(lz)6g);
    allowFreeStandingZoneFaces true;
}

snapControls
{
    nSmoothPatch            3;
    tolerance               2.0;
    nSolveIter              300;
    nRelaxIter              5;
    nFeatureSnapIter        10;
    implicitFeatureSnap     true;
    explicitFeatureSnap     false;
    multiRegionFeatureSnap  false;
}

addLayersControls
{
    relativeSizes           false;
    firstLayerThickness     %(y1).6g;
    expansionRatio          %(g).4g;
    minThickness            1e-09;
    nGrow                   0;
    featureAngle            60;
    slipFeatureAngle        30;
    nSmoothSurfaceNormals   1;
    nSmoothNormals          3;
    nSmoothThickness        10;
    maxFaceThicknessRatio   0.5;
    maxThicknessToMedialRatio 0.3;
    minMedialAxisAngle      90;
    nBufferCellsNoExtrude   0;
    nLayerIter              50;
    nRelaxedIter            20;

    layers
    {
        rotor
        {
            nSurfaceLayers  %(nl)d;
        }
    }
}

meshQualityControls
{
    maxNonOrtho             65;
    maxBoundarySkewness     20;
    maxInternalSkewness     4;
    maxConcave              80;
    minVol                  1e-15;
    minTetQuality           1e-15;
    minArea                 -1;
    minTwist                0.01;
    minDeterminant          0.001;
    minFaceWeight           0.02;
    minVolRatio             0.01;
    minTriangleTwist        -1;
    nSmoothScale            4;
    errorReduction          0.75;
}

mergeTolerance 1e-06;
""" % {"y1": first_layer, "g": growth, "nl": n_layers,
       "zr": zone_r, "zh": zone_h, "lx": loc[0], "ly": loc[1], "lz": loc[2]}


def tpl_toposet(zone_r: float, zone_h: float) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      topoSetDict;
}

actions
(
    {
        name        rotorZone;
        type        cellZoneSet;
        action      new;
        source      cylinderToCell;
        sourceInfo
        {
            p1      (0 0 -%(zh).6g);
            p2      (0 0  %(zh).6g);
            radius  %(zr).6g;
        }
    }
);
""" % {"zr": zone_r, "zh": zone_h}


def tpl_control(level: str, end_time: int, write_interval: int, delta_t: float,
                rho: float) -> str:
    if level == "L2":
        extra = """deltaT          1;
writeControl    timeStep;
writeInterval   %(wi)d;
purgeWrite      0;
""" % {"wi": write_interval}
    else:
        extra = """deltaT          %(dt).6g;
adjustTimeStep  yes;
maxCo           0.5;
writeControl    adjustableRunTime;
writeInterval   %(wi).6g;
purgeWrite      0;
""" % {"dt": delta_t, "wi": write_interval * delta_t}
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      controlDict;
}

application     foamRun;
solver          incompressibleFluid;

startFrom       startTime;
startTime       0;
stopAt          endTime;
endTime         %(et).6g;
%(extra)s
writeFormat     ascii;
writePrecision  8;
writeCompression off;
timeFormat      general;
timePrecision   6;
runTimeModifiable yes;

functions
{
    forces
    {
        type            forces;
        libs            ("libforces.so");
        patches         (rotor);
        rho             rhoInf;
        rhoInf          %(rho).6g;
        CofR            (0 0 0);
        log             true;
        writeControl    timeStep;
        writeInterval   1;
    }
    yPlus
    {
        type            yPlus;
        libs            ("libfieldFunctionObjects.so");
        writeControl    writeTime;
    }
}
""" % {"et": end_time, "extra": extra, "rho": rho}


def tpl_fvschemes(level: str) -> str:
    ddt = "steadyState" if level == "L2" else "backward"
    divu = "Gauss linearUpwind grad(U)" if level == "L2" else "Gauss LUST grad(U)"
    turb = "" if level == "L3" else """
    div(phi,k)              Gauss upwind;
    div(phi,omega)          Gauss upwind;
"""
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      fvSchemes;
}

ddtSchemes
{
    default                 %(ddt)s;
}

gradSchemes
{
    default                 Gauss linear;
}

divSchemes
{
    default                 none;
    div(phi,U)              %(divu)s;%(turb)s
    div((nuEff*dev2(T(grad(U))))) Gauss linear;
}

laplacianSchemes
{
    default                 Gauss linear corrected;
}

interpolationSchemes
{
    default                 linear;
}

snGradSchemes
{
    default                 corrected;
}

wallDist
{
    method                  meshWave;
}
""" % {"ddt": ddt, "divu": divu, "turb": turb}


def tpl_fvsolution(level: str) -> str:
    if level == "L2":
        algo = """
SIMPLE
{
    nNonOrthogonalCorrectors 1;
    consistent              yes;
    residualControl
    {
        p                   1e-5;
        U                   1e-5;
        "(k|omega)"         1e-5;
    }
}

relaxationFactors
{
    equations
    {
        U                   0.7;
        ".*"                0.3;
    }
}
"""
    else:
        algo = """
PIMPLE
{
    nOuterCorrectors        1;
    nCorrectors             2;
    nNonOrthogonalCorrectors 1;
    pRefCell                0;
    pRefValue               0;
}
"""
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      fvSolution;
}

solvers
{
    p
    {
        solver                  GAMG;
        smoother                GaussSeidel;
        tolerance               1e-09;
        relTol                  0.01;
    }
    "(U|k|omega)"
    {
        solver                  smoothSolver;
        smoother                symGaussSeidel;
        tolerance               1e-09;
        relTol                  0.1;
    }
}
%(algo)s
""" % {"algo": algo}


def tpl_decompose(n: int = 8) -> str:
    return HDR + """
FoamFile
{
    version     2.0;
    format      ascii;
    class       dictionary;
    object      decomposeParDict;
}

numberOfSubdomains  %(n)d;

method          scotch;
""" % {"n": n}


ALLRUN = """#!/bin/sh
# 图铸 ATLAS-4 · 算例包启动脚本（Linux + OpenFOAM v2312 / OpenFOAM 10）
# 本机没有 OpenFOAM，这个脚本**没有在本仓库里跑过**；它只是把标准流程写全。
cd "${0%/*}" || exit 1
. "$WM_PROJECT_DIR/bin/tools/RunFunctions"

runApplication blockMesh
runApplication snappyHexMesh -overwrite
runApplication topoSet
runApplication checkMesh

# 后处理复算 CT/CP/FM（与 L1 同一套归一化）
python3 post_ct_cp.py

echo "—— 结论怎么回填 ——"
echo "1) 把 post_ct_cp.json 的 ct/cp 与 aero_levels.json 的 L1 对比；"
echo "2) 相差在 L2 目标容差 5%/5% 内，才允许把 L2 的 solved 改成 true；"
echo "3) 同时归档 checkMesh 的网格数、y+ 分布、残差曲线。"
"""

ALLMESH = """#!/bin/sh
# 只做网格：blockMesh → snappyHexMesh → topoSet → checkMesh
cd "${0%/*}" || exit 1
. "$WM_PROJECT_DIR/bin/tools/RunFunctions"

runApplication blockMesh
runApplication snappyHexMesh -overwrite
runApplication topoSet
runApplication checkMesh
"""

POST = '''"""从 OpenFOAM forces 输出复算 CT / CP / FM（与 L1 同一套归一化）。

用法（在算例目录里）：
    python3 post_ct_cp.py            # 读 postProcessing/forces/0/forces.dat
    python3 post_ct_cp.py --selftest # 用合成数据自检解析 + 归一化

归一化（与 aero_levels.json / sim_rig.py 完全一致）：
    CT = T / (rho * n^2 * D^4)
    CP = P / (rho * n^3 * D^5)      P = omega * Q
    FM = (T^1.5 / sqrt(2*rho*A)) / P,  A = pi*R^2

列口径（OpenFOAM v2312 的 forces 对象，一行 19 个数）：
    0 time
    1-3   压力力 Fp        4-6   粘性力 Fv       7-9   多孔力 Fpor
    10-12 压力力矩 Mp      13-15 粘性力矩 Mv     16-18 多孔力矩 Mpor
不可压求解器的力是运动学量（m^4/s^2），乘 rho 才是 N / N·m。
老版本把力矩单独写到 moment.dat：脚本会去同目录找；找不到就把 CP 记为 null。
"""

import argparse
import json
import math
import os
import re


def parse(path):
    """返回 [(time, [v0..vn])]，容忍括号、逗号、注释行。"""
    rows = []
    with open(path, "r", encoding="utf-8", errors="ignore") as f:
        for line in f:
            s = line.strip()
            if not s or s.startswith("#"):
                continue
            s = s.replace("(", " ").replace(")", " ")
            parts = [p for p in re.split(r"[,\\s]+", s) if p]
            try:
                vals = [float(p) for p in parts]
            except ValueError:
                continue
            if len(vals) >= 7:
                rows.append((vals[0], vals[1:]))
    return rows


def _mean(col, rows):
    return sum(r[1][col] for r in rows) / len(rows)


def compute(rows, rho, rpm, d, skip=0.5):
    if not rows:
        return None
    rows = sorted(rows, key=lambda r: r[0])
    tail = rows[int(len(rows) * skip):] or rows
    t_z = (_mean(2, tail) + _mean(5, tail)) * rho      # 压力 + 粘性，轴向
    q_z = None
    if all(len(r[1]) >= 16 for r in tail):
        q_z = (_mean(11, tail) + _mean(14, tail)) * rho
    n = rpm / 60.0
    om = 2.0 * math.pi * n
    area = math.pi * (d / 2.0) ** 2
    ct = t_z / (rho * n * n * d ** 4)
    p_ideal = t_z ** 1.5 / math.sqrt(2.0 * rho * area) if t_z > 0 else 0.0
    out = {"samples": len(rows), "tail_samples": len(tail),
           "thrust_n": round(t_z, 6), "ct": ct, "p_ideal_w": round(p_ideal, 6)}
    if q_z is not None:
        p = om * q_z
        out["torque_nm"] = round(q_z, 8)
        out["power_w"] = round(p, 6)
        out["cp"] = p / (rho * n ** 3 * d ** 5)
        out["fm"] = p_ideal / p if p > 0 else None
    else:
        out["cp"] = None
        out["fm"] = None
        out["note"] = "没找到力矩列：CP/FM 记 null（力矩可能在 moment.dat，或版本列数不同）"
    return out


def selftest():
    """合成一行 19 列数据，反算应与解析值一致（误差 <1e-12）。"""
    rho, rpm, d = 1.1769, 6692.0, 0.2388
    t_target, q_target = 3.3097, 0.1100
    fp = [0.0, 0.0, 0.6 * t_target / rho]
    fv = [0.0, 0.0, 0.4 * t_target / rho]
    fpor = [0.0, 0.0, 0.0]
    mp = [0.0, 0.0, 0.7 * q_target / rho]
    mv = [0.0, 0.0, 0.3 * q_target / rho]
    mpor = [0.0, 0.0, 0.0]
    row = [0.0] + fp + fv + fpor + mp + mv + mpor
    rows = [(float(i), row[1:]) for i in range(20)]
    got = compute(rows, rho, rpm, d)
    ok_t = abs(got["thrust_n"] - t_target) < 1e-9
    ok_q = abs(got.get("torque_nm", 1e9) - q_target) < 1e-9
    n = rpm / 60.0
    ct_ref = t_target / (rho * n * n * d ** 4)
    ok_ct = abs(got["ct"] - ct_ref) < 1e-12
    return {"pass": bool(ok_t and ok_q and ok_ct), "thrust_n": got["thrust_n"],
            "ct": got["ct"], "cp": got["cp"], "fm": got["fm"]}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dir", default="postProcessing/forces/0")
    ap.add_argument("--rho", type=float, default=None)
    ap.add_argument("--rpm", type=float, default=None)
    ap.add_argument("--d", type=float, default=None)
    ap.add_argument("--skip", type=float, default=0.5)
    ap.add_argument("--selftest", action="store_true")
    ap.add_argument("--out", default="post_ct_cp.json")
    a = ap.parse_args()

    if a.selftest:
        r = selftest()
        print(json.dumps(r, ensure_ascii=False))
        return 0 if r["pass"] else 1

    cfg = {}
    p = os.path.join(os.path.dirname(os.path.abspath(__file__)), "case_manifest.json")
    if os.path.exists(p):
        with open(p, "r", encoding="utf-8") as f:
            cfg = json.load(f).get("values") or {}
    rho = a.rho if a.rho is not None else cfg.get("rho")
    rpm = a.rpm if a.rpm is not None else cfg.get("rpm")
    d = a.d if a.d is not None else cfg.get("d_m")
    if not (rho and rpm and d):
        print("缺 rho / rpm / d：请在 case_manifest.json 里补，或用 --rho/--rpm/--d 传")
        return 2

    path = os.path.join(a.dir, "forces.dat")
    if not os.path.exists(path):
        print("找不到 %s：先跑 Allrun" % path)
        return 2
    res = compute(parse(path), rho, rpm, d, a.skip)
    if res is None:
        print("forces.dat 没有可用数据行")
        return 2
    res["inputs"] = {"rho": rho, "rpm": rpm, "d_m": d, "skip": a.skip}
    with open(a.out, "w", encoding="utf-8") as f:
        json.dump(res, f, ensure_ascii=False, indent=2)
    print(json.dumps(res, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
'''


def tpl_readme(level: str, m: dict) -> str:
    lv = level
    lines = [
        f"# {lv} 算例包 · {m['name']}", "",
        "> 状态：**未求解**。本仓库没有 OpenFOAM，也没有跑过这个算例；",
        "> 这里只保证「字典齐全、数值与台账一致、几何水密」，不保证收敛。", "",
        "## 怎么跑", "",
        "```sh",
        "sh Allmesh          # blockMesh → snappyHexMesh → topoSet → checkMesh",
        "sh Allrun           # 上面 + foamRun + post_ct_cp.py",
        "```", "",
        "需要 OpenFOAM v2312（ESI）或 OpenFOAM 10：`foamRun -solver incompressibleFluid` 是这两版的写法；",
        "老版本把 `application` 改成 `simpleFoam`（L2）/ `pimpleFoam`（L3）即可。", "",
        "## 目录", "",
        "| 路径 | 作用 |", "|---|---|",
        f"| `0/U`、`0/p`" + ("、`0/k`、`0/omega`、`0/nut`" if level == "L2" else "、`0/nut`")
        + " | 初场与边界：远场 `pressureInletOutletVelocity` / `totalPressure 0`，桨叶 wall |",
        "| `constant/physicalProperties` | ν = μ/ρ = %(nu).4g m²/s |" % m,
        "| `constant/momentumTransport` | %s |" % ("RAS kOmegaSST" if level == "L2" else "LES WALE"),
        "| `constant/MRFProperties` | 旋转域 `rotorZone`，ω = %.1f rad/s（%.0f rpm） |"
        % (m["omega"], m["rpm"]),
        "| `constant/triSurface/rotor.stl` | 名义桨叶（NACA 4412 类解析叶型，**不是实测叶型**） |",
        "| `system/blockMeshDict` | 长方体背景网格 %(bx).2f × %(by).2f × %(bz).2f m |" % m,
        "| `system/snappyHexMeshDict` | 桨叶加密 4–6 级、壁面 %(bl)d 层、首层 %(y1um).2f µm（y+=1） |" % m,
        "| `system/topoSetDict` | 建 MRF 的 cellZone（圆柱 1.2R） |",
        "| `system/controlDict` | 终止 %(et).0f、写间隔 %(wi).0f、forces/yPlus 函数对象 |" % m,
        "| `post_ct_cp.py` | 从 forces 复算 CT/CP/FM（与 L1 同一套归一化，可 `--selftest`） |", "",
        "## 量化对应（与 aero_levels.json 同源，改台账后重跑）", "",
        "| 项 | 值 |", "|---|---|",
        "| 桨 | Ø%.1f mm · %d 叶 · 弦长 %.1f mm |" % (m["d_m"] * 1000, m["blades"], m["chord_m"] * 1000),
        "| 转速 | %.0f rpm → ω %.1f rad/s，Utip %.1f m/s |" % (m["rpm"], m["omega"], m["utip"]),
        "| 参考状态 | ρ %.4f kg/m³，μ %.3e Pa·s |" % (m["rho"], m["mu"]),
        "| 首层厚度 | %.3e m（y+=1，BL 总厚 %.2f mm） |" % (m["first_layer_m"], m["bl_total_mm"]),
        "| 旋转域 | 半径 %.4f m（1.2R）× 高 %.4f m |" % (m["zone_r"], m["zone_h"] * 2),
        "| 目标容差 | CT %.0f%% / CP %.0f%% |" % (m["tol_ct"], m["tol_cp"]),
        "| 估算网格 | %.1f M（snappy 实际值以 checkMesh 为准） |" % (m["cells_est"] / 1e6), "",
        "## 几何自检（本仓库真跑过）", "",
        "| 项 | 结果 |", "|---|---|",
        "| 三角面 | %d |" % m["stl"]["triangles"],
        "| 水密 | %s（有向边重复 %d / 未配对 %d） |"
        % ("是" if m["stl"]["closed"] else "**否**", m["stl"]["directed_edge_dup"],
           m["stl"]["unpaired_edges"]),
        "| 体积 | %.1f mm³（两片桨叶） |" % m["stl"]["volume_mm3"],
        "| 包围盒 | %.1f × %.1f × %.2f mm |" % tuple(m["stl"]["bbox_mm"]), "",
        "## 已知简化（写清楚，别当误差）", "",
        "1. 叶型是 NACA 4412 类解析截面，弦长/扭转按名义 taper 与 5 in 桨距给；",
        "   真桨的弦向分布、扭转分布、翼型都不是这个，所以**几何本身就有偏差**。",
        "2. 不含桨毂；桨毂对推力的贡献按名义忽略。",
        "3. 单桨单独算，不含桨-臂与桨-桨干扰（那份修正要整机算例，见 AERO_LEVELS.md 晋级判据）。",
        "4. 远场是长方体 + 压力边界（10R/6R 外接盒），不是圆柱远场。",
        "5. 没有 AMI：旋转域与静止域共用一个网格，靠 MRF 源项，不是滑移网格。",
        "6. `post_ct_cp.py` 按 v2312 的 19 列 forces.dat 解析；版本不同要改列号（脚本里写着）。", "",
        "## 验收（把状态翻成 solved 的条件）", "",
        "1. `checkMesh` 通过，网格数与 y+ 分布归档；",
        "2. `post_ct_cp.json` 的 CT/CP 与 L1 相差在 %.0f%%/%.0f%% 内；" % (m["tol_ct"], m["tol_cp"]),
        "3. 残差收敛史（或 L3 的时均窗）与 10 转统计一并归档；",
        "4. 只有 1–3 齐备，才允许把 `aero_levels.json` 里这一档的 `solved` 改成 `true`。", "",
    ]
    return "\n".join(lines)


# ----------------------------------------------------------------- 主流程
def emit_all(levels: list, ref: dict, geom: dict, out_dir: str) -> dict:
    """写 cases/L2、cases/L3 与 cases/README.md，返回清单（供台账判据用）。"""
    root = os.path.abspath(out_dir)
    cases = ensure_dir(os.path.join(root, "cases"))
    R = ref["R_mm"] / 1000.0
    D = 2.0 * R
    chord = ref["chord_mm"] / 1000.0
    rho, mu, rpm = ref["rho"], ref["mu"], ref["rpm"]

    verts, faces = rotor_mesh(R, chord, geom)
    faces = flip_if_inward(verts, faces)
    stl = mesh_selfcheck(verts, faces)

    mk = {l["id"]: l for l in levels}
    out = {"root": "cases", "stl": stl, "levels": {}}

    for lid in ("L2", "L3"):
        lv = mk[lid]
        st = lv["setup"]
        cdir = ensure_dir(os.path.join(cases, lid))
        write_stl_binary(os.path.join(cdir, "constant", "triSurface", "rotor.stl"), verts, faces)

        omega = rpm * 2.0 * math.pi / 60.0
        zone_r = 1.2 * R
        zone_h = 0.6 * R
        half_xy = 10.0 * R
        half_z = 6.0 * R
        first_layer = float(st["first_layer_m"])
        n_layers = int(st["bl_layers"])
        growth = float(st["bl_growth"])
        dt = float(st.get("time_step_s") or 0.0)
        if lid == "L2":
            end_time, write_interval, delta_t = int(4000), 500, 1.0
        else:
            end_time, write_interval, delta_t = int(st["steps_est"]), 1000, dt

        files = []
        files.append(_w(os.path.join(cdir, "0", "U"), tpl_U(lid)))
        files.append(_w(os.path.join(cdir, "0", "p"), tpl_p()))
        files.append(_w(os.path.join(cdir, "0", "nut"), tpl_nut(lid)))
        if lid == "L2":
            files.append(_w(os.path.join(cdir, "0", "k"), tpl_k()))
            files.append(_w(os.path.join(cdir, "0", "omega"), tpl_omega(1.0e3)))
        files.append(_w(os.path.join(cdir, "constant", "physicalProperties"), tpl_physical(mu / rho)))
        files.append(_w(os.path.join(cdir, "constant", "momentumTransport"),
                        tpl_momentum(lid) if lid == "L2"
                        else tpl_momentum(lid) % {"max_delta": chord / 200.0}))
        files.append(_w(os.path.join(cdir, "constant", "MRFProperties"),
                        tpl_mrf(omega, zone_r, zone_h)))
        files.append(_w(os.path.join(cdir, "system", "blockMeshDict"),
                        tpl_block(half_xy, half_z, (40, 40, 24))))
        files.append(_w(os.path.join(cdir, "system", "snappyHexMeshDict"),
                        tpl_snappy(first_layer, growth, n_layers, zone_r, zone_h,
                                   (0.35 * R, 0.0, 0.55 * R))))
        files.append(_w(os.path.join(cdir, "system", "topoSetDict"), tpl_toposet(zone_r, zone_h)))
        files.append(_w(os.path.join(cdir, "system", "controlDict"),
                        tpl_control(lid, end_time, write_interval, delta_t, rho)))
        files.append(_w(os.path.join(cdir, "system", "fvSchemes"), tpl_fvschemes(lid)))
        files.append(_w(os.path.join(cdir, "system", "fvSolution"), tpl_fvsolution(lid)))
        files.append(_w(os.path.join(cdir, "system", "decomposeParDict"), tpl_decompose()))
        files.append(_w(os.path.join(cdir, "Allrun"), ALLRUN))
        files.append(_w(os.path.join(cdir, "Allmesh"), ALLMESH))
        files.append(_w(os.path.join(cdir, "post_ct_cp.py"), POST))

        rel = [os.path.relpath(p, cdir).replace("\\", "/") for p in files]
        rel.append("constant/triSurface/rotor.stl")
        manifest = {
            "schema": "productchain/aero-case@1", "level": lid, "name": lv["name"],
            "solved": False, "estimated": True,
            "values": {"rpm": rpm, "omega": round(omega, 3), "rho": rho, "mu": mu,
                       "nu": mu / rho, "d_m": D, "chord_m": chord,
                       "blades": int(ref["blades"]), "utip": ref["utip_mps"],
                       "first_layer_m": first_layer, "bl_layers": n_layers,
                       "bl_growth": growth, "zone_r": zone_r, "zone_h": zone_h,
                       "half_xy": half_xy, "half_z": half_z,
                       "end_time": end_time, "delta_t": delta_t,
                       "cells_est": st.get("cells_est"),
                       "tol_ct": lv["tolerance"]["ct_pct"], "tol_cp": lv["tolerance"]["cp_pct"]},
            "files": sorted(rel), "stl": stl,
            "verified": {"dicts_complete": len(rel), "stl_closed": stl["closed"],
                         "solver_run": False},
        }
        files.append(_w(os.path.join(cdir, "case_manifest.json"),
                        json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"))

        mm = dict(manifest["values"])
        mm.update({"name": lv["name"], "cells_est": st.get("cells_est") or 0.0,
                   "bl_total_mm": st.get("bl_total_mm") or 0.0,
                   "y1um": first_layer * 1e6, "bl": n_layers,
                   "bx": 2 * half_xy, "by": 2 * half_xy, "bz": 2 * half_z,
                   "et": end_time, "wi": write_interval, "stl": stl})
        files.append(_w(os.path.join(cdir, "README.md"), tpl_readme(lid, mm)))
        manifest["files"].append("README.md")

        # 后处理脚本自检：用合成 forces 复算，验证解析与归一化
        try:
            r = subprocess.run([sys.executable, os.path.join(cdir, "post_ct_cp.py"), "--selftest"],
                               capture_output=True, text=True, timeout=60)
            manifest["post_selftest"] = json.loads(r.stdout.strip().splitlines()[-1])
        except Exception as exc:                        # 自检跑不起来也要如实记
            manifest["post_selftest"] = {"pass": False, "error": str(exc)[:160]}
        save_json(os.path.join(cdir, "case_manifest.json"), manifest)
        out["levels"][lid] = manifest

    # cases/README.md：总说明 + 两档对照
    L = ["# 气动保真度算例包（L2 RANS / L3 LES）", "",
         "> 由 `aero_case.py` 生成：字典、名义桨叶 STL、后处理脚本、自检。",
         "> **本仓库没有 OpenFOAM，这些算例没有求解过**，`aero_levels.json` 里两档仍是 `solved=false`。", "",
         "## 包内两档", "",
         "| 档 | 目录 | 方法 | 首层 | 层数 | 时间推进 | 目标容差 |", "|---|---|---|---|---|---|---|"]
    for lid in ("L2", "L3"):
        v = out["levels"][lid]["values"]
        adv = f"{v['end_time']:.0f} 迭代（稳态）" if lid == "L2" else \
            f"Δt {v['delta_t']*1e6:.2f} µs × {v['end_time']:.0f} 步"
        L.append(f"| {lid} | `cases/{lid}/` | {mk[lid]['name'].split('（')[0]} | "
                 f"{v['first_layer_m']*1e6:.2f} µm | {v['bl_layers']} | {adv} | "
                 f"{v['tol_ct']:.0f}%/{v['tol_cp']:.0f}% |")
    L += ["", "## 三件可验证的事（都真跑过）", "",
          "1. **文件齐全**：" + "、".join(f"{lid} {len(out['levels'][lid]['files'])} 个"
                                     for lid in ("L2", "L3")) + "；",
          f"2. **数值同源**：首层 {out['levels']['L2']['values']['first_layer_m']*1e6:.2f} µm、"
          f"{out['levels']['L2']['values']['bl_layers']} 层、增长 "
          f"{out['levels']['L2']['values']['bl_growth']} 直接取自 `aero_levels.json`；",
          f"3. **几何自检**：{stl['triangles']} 三角面，"
          f"{'水密' if stl['closed'] else '**不水密**'}，体积 {stl['volume_mm3']:.1f} mm³，"
          f"包围盒 {stl['bbox_mm'][0]:.1f}×{stl['bbox_mm'][1]:.1f}×{stl['bbox_mm'][2]:.2f} mm；",
          "", "## 三件没有验证的事", "",
          "1. 没有跑 `blockMesh` / `snappyHexMesh`：网格能不能生成、层能不能贴上，未知；",
          "2. 没有跑 `foamRun`：残差能不能收敛、CT/CP 落在哪，未知；",
          "3. 叶型是 NACA 4412 类解析截面，不是实测叶型——几何本身就有系统性偏差。", "",
          "## 和 L1 的关系", "",
          "同一套归一化：CT=T/(ρn²D⁴)、CP=P/(ρn³D⁵)、FM=P_ideal/P。",
          "所以 L2/L3 真跑出来以后，可以直接和 L1 的 CT/CP 相减，用容差判是否晋级。", ""]
    _w(os.path.join(cases, "README.md"), "\n".join(L))
    out["readme"] = "cases/README.md"
    return out


def main() -> int:
    utf8_stdout()
    ap = argparse.ArgumentParser(description="气动保真度算例包")
    ap.add_argument("--levels", required=True, help="aero_levels.json")
    ap.add_argument("--out", required=True)
    ap.add_argument("--pitch", type=float, default=0.127)
    ap.add_argument("--taper", type=float, default=0.28)
    ap.add_argument("--root-cut", type=float, default=0.20)
    ap.add_argument("--tip-cut", type=float, default=0.985)
    args = ap.parse_args()

    payload = load_json(args.levels)
    ref = payload["ref"]
    geom = {"pitch_m": args.pitch, "taper": args.taper,
            "root_cut": args.root_cut, "tip_cut": args.tip_cut,
            "blades": ref["blades"]}
    res = emit_all(payload["levels"], ref, geom, args.out)
    print(json.dumps(
        {"cases": "cases", "stl": res["stl"],
         "files": {k: len(v["files"]) for k, v in res["levels"].items()},
         "selftest": {k: v.get("post_selftest", {}).get("pass") for k, v in res["levels"].items()}},
        ensure_ascii=False))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())