"""OpenCASCADE 回读脚本（py -3.11）：把 shipped STEP 再读一遍，证明不是自建写出器自说自话。"""

from __future__ import annotations

import json
import sys

from OCP.BRep import BRep_Tool
from OCP.BRepAdaptor import BRepAdaptor_Surface
from OCP.BRepBndLib import BRepBndLib
from OCP.BRepCheck import BRepCheck_Analyzer
from OCP.BRepGProp import BRepGProp
from OCP.Bnd import Bnd_Box
from OCP.GProp import GProp_GProps
from OCP.IFSelect import IFSelect_ReturnStatus
from OCP.STEPControl import STEPControl_Reader
from OCP.TopAbs import TopAbs_EDGE, TopAbs_FACE, TopAbs_SHELL, TopAbs_SOLID
from OCP.TopExp import TopExp_Explorer
from OCP.TopoDS import TopoDS

NAMES = {0: "Plane", 1: "Cylinder", 2: "Sphere", 3: "Cone", 4: "Torus",
         5: "Bezier", 6: "BSpline", 8: "Revolution", 9: "Extrusion", 10: "Offset"}


def count(shape, kind):
    n = 0
    ex = TopExp_Explorer(shape, kind)
    while ex.More():
        n += 1
        ex.Next()
    return n


def main():
    plan_path, out_path = sys.argv[1], sys.argv[2]
    plan = json.load(open(plan_path, encoding="utf-8"))
    out = {"parts": {}}
    for p in plan["parts"]:
        rec = {"part": p["part"]}
        try:
            rd = STEPControl_Reader()
            status = rd.ReadFile(p["step"])
            if status != IFSelect_ReturnStatus.IFSelect_RetDone:
                raise RuntimeError(f"ReadFile 状态 {status}")
            rd.TransferRoots()
            sh = rd.OneShape()
            if sh.IsNull():
                raise RuntimeError("读入空 shape")
            census, radii = {}, []
            ex = TopExp_Explorer(sh, TopAbs_FACE)
            while ex.More():
                ad = BRepAdaptor_Surface(TopoDS.Face(ex.Current()), True)
                t = ad.GetType()
                name = NAMES.get(int(t), "Other")
                census[name] = census.get(name, 0) + 1
                if name == "Cylinder":
                    radii.append(round(ad.Cylinder().Radius(), 4))
                ex.Next()
            vp, ap = GProp_GProps(), GProp_GProps()
            BRepGProp.VolumeProperties_s(sh, vp)
            BRepGProp.SurfaceProperties_s(sh, ap)
            bb = Bnd_Box()
            BRepBndLib.AddOptimal_s(sh, bb, False, False)
            bb.SetGap(0.0)
            mn, mx = bb.CornerMin(), bb.CornerMax()
            rec.update({
                "ok": True, "valid": bool(BRepCheck_Analyzer(sh).IsValid()),
                "check_ok": bool(BRepCheck_Analyzer(sh).IsValid()),
                "solids": count(sh, TopAbs_SOLID), "shells": count(sh, TopAbs_SHELL),
                "faces": count(sh, TopAbs_FACE), "edges": count(sh, TopAbs_EDGE),
                "volume_mm3": round(vp.Mass(), 3), "area_mm2": round(ap.Mass(), 3),
                "bbox_mm": [round(mx.X() - mn.X(), 3), round(mx.Y() - mn.Y(), 3),
                            round(mx.Z() - mn.Z(), 3)],
                "surfaces": census, "radii_mm": sorted(set(radii)),
            })
        except Exception as exc:
            rec.update({"ok": False, "error": str(exc)[:300]})
        out["parts"][p["part"]] = rec
    with open(out_path, "w", encoding="utf-8") as f:
        json.dump(out, f, ensure_ascii=False)


if __name__ == "__main__":
    main()