# 第三方 CAD 校验（FreeCAD / OpenCASCADE）

- 生成时间：2026-12-14T23:54:12+08:00
- 打开内核：OpenCASCADE 8.0.1.1.0 (OCP)
- 校验件数：7，通过 7，失败 0
- 圆环面（TOROIDAL）总数：24
- KiCad OCC 导入：ok（STEP file 'C:/Users/29427/AppData/Local/Temp/pc_kicad_step_e04ygmir/kicad_roundtrip.step' created.

）

| 件 | 实体数 | 体积 mm³ | 圆环面 | 圆柱面 | 公差属性 | 判定 |
|---|---|---|---|---|---|---|
| main_frame | 1 | 12998.899 | 8 | 19 | 有 | PASS |
| battery_tray | 1 | 5142.185 | 0 | 24 | 有 | PASS |
| camera_bracket | 1 | 650.611 | 8 | 16 | 有 | PASS |
| pogo_bracket | 1 | 721.598 | 0 | 12 | 有 | PASS |
| button_bracket | 1 | 316.506 | 8 | 14 | 有 | PASS |
| dock_base | 1 | 14851.995 | 0 | 16 | 有 | PASS |
| pcb_board | 1 | 4318.627 | 0 | 4 | 有 | PASS |

边界：

- 只证明「第三方 CAD 能打开、几何合法、圆角是真曲面、公差属性在文件里」；
- 不证明供应商工艺能力、不证明打样/装配实测；孔位仍是设计假设，投产前需按实物配作。
