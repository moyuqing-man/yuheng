# 未展示区域与可见性规范

3D 资产必须"可拆、可合、可烘"，前提是部位集合完整。原稿只有一张朝向镜头的图，
因此凡是图中没有画到的体积，都要按本规范补出来，并在标注里留下可追溯的依据。

## 1. 三个字段

```json
{
  "id": "M3.7",
  "label": "右后桨叶",
  "level": 2,
  "parent": "M3",
  "bbox": [0.72, 0.06, 0.16, 0.1],
  "visibility": "occluded",
  "inference": "symmetric",
  "confidence": 0.72,
  "hypothesis": true,
  "note": "原图为四旋翼，右后桨被机臂挡住且出画；按左前桨对称补"
}
```

| 字段 | 必填 | 取值 | 说明 |
|---|---|---|---|
| `visibility` | 是 | `visible` / `partial` / `occluded` | 决定 3D 阶段是否参与剪影硬判据 |
| `inference` | 是 | `symmetric` / `anatomy` / `mechanism` / `continuation` / `none` | 补全依据 |
| `confidence` | 是 | 0–1 | `occluded` + `inference=none` 必须 ≤ 0.4 |
| `hypothesis` | 是 | true/false | 任何推断件都置 true |
| `note` | 建议 | 文本 | 一句话说明为什么这样补 |

## 2. 判定与补全顺序

1. **先看对称**：同一模块的成对件（双桨、双臂、双耳、双眼、双腿）只要一侧完整可见，
   另一侧按镜像补：`inference: symmetric`，`confidence` 取可见侧的 0.8 倍。
2. **再看结构延续**：出画的末端（桨尖、脚垫、发梢、裙摆、管线）沿可见段的切线方向延长，
   长度按同类件比例给：`continuation`。
3. **再看机械/解剖常识**：机身内部电池仓、电机轴、耳后、颈后这类"必然存在但看不见"的结构，
   只给占位体积（不编造纹理细节）：`mechanism` / `anatomy`。
4. **都没有**：`inference: none` + `confidence ≤ 0.4` + `note` 写明"无可靠依据，仅占位"。

禁止：把看不见的部位直接省略（3D 会缺件）、把看不见的部位写成 `visible`（3D 会把它当剪影硬判据）、
用"应该差不多"这类自我肯定替代依据说明。

## 3. 与 3D 阶段的接口

- `model3d-output` 的 `build_from_lineart` 会读取 `visibility` / `confidence`：
  - `visible`：`confidence` 照抄；
  - `partial` / `occluded`：`confidence × 0.7`，并在 `source.visibility_declared = true`；
  - 缺失字段：3D 自检报 `VISIBILITY_UNMARKED`，无法区分"图中可见"与"推断"。
- 自检里 `PART_FRAME_MISMATCH` 对低置信度件只提示、不判失败；`SILHOUETTE_MISS` 只统计 ink 线覆盖，
  推断件没有线可覆盖，不参与该指标。

## 4. 掩码必须有效

`02_mask.png` 是 3D 阶段剪影对比的唯一硬依据：

- 覆盖率必须在 0.02–0.95 之间，且不能全白/全黑；
- 浅色主体 + 浅背景（白机身、白墙、肤色）时，`binary_fill_holes` 往往补不出内部，
  必须走"闭合轮廓 + 填洞"或抠图（GrabCut/rembg），把主体整体填实；
- 掩码不合格时 3D 阶段会报 `MASK_APPROXIMATE` 并要求回上游重跑，而不是把 3D 判为不合格。