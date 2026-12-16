# fixtures/demo · 最小演示数据

解压/克隆后不装 Rust / Python，也能让验证台、门禁与报告中心有真实数据可看。

数据全部从本仓库既有产物中挑选，保持原文件名与结构，daemon 在 `deliverables/…`、`output/…`
缺失时按相同相对路径回退到本目录，并在返回结果里标注 `source: "fixtures/demo"`。

| 路径 | 来源 | 用途 |
|---|---|---|
| `output/drone-full/docs/sim/*.json` | 样件 Atlas-4 仿真与试验台报告 | 门禁/3D 试验台/风洞实测/仿真报告/实时物理 |
| `deliverables/drone-product/**` | Atlas-4 产品链门禁与结论 | 门禁看板与项目总览 |
| `deliverables/drone3d/{asset.json,meshes.js,step_validate.json,selfcheck.json,…}` | Atlas-4 整机 3D 资产（不含大体积 GLB/OBJ/STL） | 验证台 3D 拆件网格与自检 |
| `deliverables/bike-hook/**` | 小样 bike-hook 的资产与实验室 JSON | 轻量资产与实验室报告 |

边界：这里只放最小必要数据（< 20MB）；大体积二进制与交付 zip 不入库。数据为既有样件产出，
不代表已打样或已实测，结论口径以其原始报告中的 `pending` / `measured` 字段为准。
