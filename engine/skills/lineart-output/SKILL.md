---
name: lineart-output
title: 线稿输出（人造物 / 生命体 通用）
description: 用多模态 + 抽帧，把视频或图片主体转成细节保真线稿，再提纯成"只留结构线"的抽象结构线稿（去阴影、去斑杂，可导出矢量路径），做分级拆解标注、色彩分析与几何拆解，并经联网查证与一致性校验后交付。人造物按"模块→子模块→零件"，生命体按"器官→器官内结构→可建模几何基元"，色彩按"大部位色系→小部位色系→同色系差异"。
---

# 线稿输出（合并版）

本技能是「视频主体线稿标注总结 Skill」与「生物线稿色彩分析技能升级」的合并版：**一条主链，两套判断标准**。

- 主体类型 = `artifact`（人造物）：L1 模块 / L2 子模块 / L3 零件。
- 主体类型 = `creature`（生命体，含骨架）：L1 器官 / L2 器官内结构 / L3 可建模几何基元；色彩分析与几何拆解为**强制环节**。
- 输入可以是视频、单张图片或多张图片。

## 何时使用

- 用户说"线稿输出""转线稿""抽帧做线稿""给这个主体做部位标注""分析人物/生物结构""输出建模用几何结构"。
- 输入为视频、图片、截图、手绘稿，或文字描述 + 素材。

## 质量红线（任何一条不满足，不得交付）

1. 线稿不得丢失睫毛、虹膜、唇线、发丝、细杆、缝隙这类细节；主体外不得残留背景轮廓。
2. **结构线稿必须去阴影、去斑杂**：柔和阴影过渡、材质纹理、短碎笔不得进入 `02c_lineart_abstract.png`；轮廓保留率 ≥ 0.95、长线占比 ≥ 0.75。建模只看结构线稿，细节线稿仅用于保真核对。
3. 标注三级齐全，同级编号唯一，父级必须存在；标签碰撞 = 0。
4. 所有主体都必须有色彩分析与几何拆解；生命体额外要求器官 → 器官内结构 → 几何基元三级齐全。
5. 联网查证必须有来源 URL；查不到就写"没有可靠资料"，禁止"我觉得没问题/应该没问题"。
6. 一致性校验 `pass: true` 才允许打包；不通过必须返工并记录修改。
7. **`02_mask.png` 必须有效**（主体区域非空、非全白、覆盖率在 0.02–0.95），否则 3D 阶段无法做剪影对比；浅色主体/白底照要用闭合轮廓或抠图补出主体掩码。
8. **每个部位必须声明可见性**：`visibility`（`visible` / `partial` / `occluded`）+ `inference`（推断依据）。图片没展示的地方不许留空，必须按对称先验/结构常识补出并标 `hypothesis: true`。

## 主链（11 步，顺序不可跳）

### 1. 环境自检 `scripts/env_check.py`

```bash
python scripts/env_check.py --model-name "<当前模型>" --declare-video yes|no --declare-image yes|no --out runs/<name>/env.json
```

- 记录模型名、是否原生支持视频输入、Python/依赖/ffmpeg/CJK 字体。
- 模型不支持视频，或未声明，一律走抽帧；ffmpeg 优先用系统二进制，缺失时回退 `imageio-ffmpeg` 内置二进制，再不行用 OpenCV 解码。
- `blocking: true` 时先解决依赖，不得继续。

### 2. 输入与选帧 `scripts/extract_frames.py`

```bash
python scripts/extract_frames.py --input <video|image|dir> --query "<文字描述的主体>" \
  --mode hybrid --max-frames 12 --out runs/<name>/frames
```

- 视频：`hybrid`（切镜 + 等间隔 + 清晰度/显著度排序）、`scene`、`uniform`；去重后输出候选帧、`contact_sheet.png`、`frames.json`、`selection.json`。
- 必须选出**能完整展示文字描述主体**的帧；无该镜头时取"出场率最高 + 清晰度最高"的帧，并在 `selection.json` 写明理由。
- 图片：直接复制为首帧，不做放大。
- 由多模态模型在候选帧中确认最终帧，写回 `selection.json.selected`；`--out runs/<name>/frames` 时会自动把最终帧复制到 `runs/<name>/00_selected_frame.jpg`。

### 3. 线稿 `scripts/lineart.py`

```bash
python scripts/lineart.py --image runs/<name>/00_selected_frame.jpg --out runs/<name>/lineart \
  --subject bbox:x,y,w,h --detail high
```

- 多尺度 XDoG + Canny 强轮廓 + 弱细节阈值；`--subject` 给主体框时先隔离主体（GrabCut），细长末端从边缘图补回掩码。
- 主体掩码兜底链：多档内缩框 GrabCut（按"墨线召回 + **边界贴合率**"评分 → 拟合到背景、只圈到几条线的候选会被拒）→ **墨线围合**（用画出的轮廓闭合后从画外灌入取补集，浅色主体最稳）→ 边缘泛洪/背景色差。`--mask-only` 可只对裁好的主体图重算 `02_mask.png`。
- 去掉投影/背景墨线，按墨线紧裁（`lineart_stats.json.crop` 记录裁切偏移）。
- 产物：`01_original_subject.png`、`02_lineart.png`（细节线稿）、`02_lineart_gray.png`（强弱分层灰阶）、`02_mask.png`、`lineart_stats.json`（墨线密度、边缘召回、掩码外残留）。
- **注意**：后续 `annotations.json` 的归一化坐标以紧裁后的 `01_original_subject.png` 为基准，不是原始照片；写坐标前先用 `grid_preview.py` 看图。

### 4. 抽象结构线稿（建模主用）`scripts/abstract_lineart.py`

```bash
python scripts/abstract_lineart.py --subject runs/<name>/lineart/01_original_subject.png \
  --lineart runs/<name>/lineart/02_lineart.png --lineart-gray runs/<name>/lineart/02_lineart_gray.png \
  --mask runs/<name>/lineart/02_mask.png --out runs/<name>/lineart
```

细节线稿直接拿去建模会把阴影过渡、材质纹理、斑杂短笔一起当成结构，出来的 3D 体积是脏的。这一步把线稿"提纯"成结构线：

- **阴影抑制**：Otsu 自适应梯度门限，柔和阴影/反射过渡整条丢弃（`--shade`，默认 0.30，越大越干净）。
- **长短分层**：按墨线强度截断（`--strong`，默认 128 保留整条线稿；给 70~90 只留强轮廓，适合头发/织物多的素材）。
- **斑杂清除**：形态学毛刺剪除（`--prune-ratio`）+ 纹理密集区短枝剪除（`--texture-density` / `--texture-keep-ratio`），斑点、网点、发丝碎笔整条消失，闭合轮廓不受影响。
- **结构重建**：LSD 长直线 + 主体轮廓简化后保留，保证外形闭合、可封体积；骨架化后按 `--stroke` 统一笔宽。
- 产物：`02c_lineart_abstract.png`（结构线稿）、`02c_lineart_abstract_overlay.png`（原图淡底 + 红线）、`abstract_paths.json`（矢量 polyline，可直接给建模/Blender 当参考线）、`abstract_report.json`（轮廓保留率 / 线密度 / 长线占比门禁）。
- **后续标注、色彩、几何、校验一律用 `02c_lineart_abstract.png`**；`02_lineart.png` 只用于保真核对。

结构线稿的取舍口径与调参见 `references/abstract-lineart-spec.md`。

### 5. 类型判定与三级拆解标注 `scripts/annotate.py`

```bash
python scripts/annotate.py --original runs/<name>/lineart/01_original_subject.png \
  --lineart runs/<name>/lineart/02c_lineart_abstract.png --annotations runs/<name>/annotations.json \
  --type creature --out runs/<name>/annotate
```

判断标准：

| 级别 | artifact（人造物） | creature（生命体） |
|---|---|---|
| L1 | 功能模块（机身 / 动力 / 云台 / 起落架） | 器官级（面部 / 眼 / 鼻 / 口 / 耳 / 头发 / 四肢 / 躯干 / 骨架段） |
| L2 | 子模块（机臂 / 电机 / 桨叶 / 增稳架） | 器官内结构（睫毛 / 上眼睑 / 眼球 / 虹膜 / 瞳孔 / 上下唇 / 鼻翼 / 耳廓） |
| L3 | 零件（螺丝 / 卡扣 / 线束 / 轴承） | 可建模几何基元（球 / 椭球 / 圆柱 / 圆锥 / 方体 / 平面 / 曲线） |

- 坐标一律用**归一化 0–1** 的 `bbox` 或 `polygon`，见 `templates/annotations.example.json`。
- 生命体必须逐级拆到位：器官 → 器官内结构 → 能重复构建的几何结构；缺 L3 的部位要写明原因。
- 不同色系区级，同一色系的浅深表示层级/深度。标注图用**编号徽标 + 分级图例**：部位上只放小编号圆点（径向避让 + 细引线），图例按色系分组列出编号、名称、功能与下级结构；禁止用 bbox 整块填色或给每个部位画方框（读不出结构），也不做多栏标签墙。
- 产物：`03_annotated_with_legend.png`、`parts/<id>_<label>.png`（原图裁剪）、`parts/<id>_<label>_lineart.png`（部位线稿）、`annotations.enriched.json`。

标注细则见 `references/annotation-spec.md`。

### 5b. 未展示区域（图片没画到的地方，必须补）

原稿只画了朝向镜头的一面，背面、内侧、被遮挡件、被裁掉的末端都"没展示"。3D 阶段要能用，就必须在标注里补齐：

| 字段 | 取值 | 含义 |
|---|---|---|
| `visibility` | `visible` / `partial` / `occluded` | 图中完整可见 / 部分被挡 / 完全不可见 |
| `inference` | `symmetric` / `anatomy` / `mechanism` / `continuation` / `none` | 补全依据：对称先验 / 解剖常识 / 机械结构 / 沿结构延续 / 无依据 |
| `confidence` | 0–1 | 推断可信度；`occluded` 且 `inference=none` 不得 ≥0.5 |
| `hypothesis` | true/false | 一切推断件都置 true，便于 3D 阶段降权 |

规则：

- 同一模块的左右/上下对称件，未画出的那侧按对称件镜像补出（`inference: symmetric`），并写进 annotations。
- 被前景挡住的内部结构（如机身内部的电池、头后侧的发际线）按功能常识补（`mechanism` / `anatomy`），只给占位体积与位置，不编造细节纹理。
- 画面外被裁掉的末端（桨尖、脚垫、发梢）沿结构延续补（`continuation`），并在 `note` 写明"出画"。
- 没依据又必须占位的，写 `inference: none` + `confidence ≤ 0.4`，3D 阶段按低置信度处理（不参与剪影硬判据）。
- 补全件同样要进 `parts/`、`geometry_params.json` 与色彩报告，否则 3D 会缺件。

规范见 `references/occlusion-spec.md`。

### 6. 色彩分析（所有主体必做）`scripts/color_analyze.py`

```bash
python scripts/color_analyze.py --image runs/<name>/lineart/01_original_subject.png \
  --lineart runs/<name>/lineart/02c_lineart_abstract.png --annotations runs/<name>/annotations.json \
  --out runs/<name>/color
```

- 判定顺序：**大部位色系 → 小部位色系 → 同色系内的明度/饱和度/色相/冷暖差异**。
- 生命体：面部、眼、唇、发要分别给色系，并给出同色系差异（如眼球与虹膜的明度差、上下唇的饱和度差）。
- 人造物：按功能模块给主色（机身、机臂、桨叶、云台），再细分到子模块/零件的材质色差（金属、塑料、橡胶）。
- 产物：`color_report.json`、`color_palette.png`（色卡分析图）、`lineart_color.png`（色彩直接附加在线稿上）。
- 色系与差异规则见 `references/color-spec.md`。

### 7. 几何拆解（所有主体必做，供建模）`scripts/geometry.py`

```bash
python scripts/geometry.py --lineart runs/<name>/lineart/02c_lineart_abstract.png \
  --annotations runs/<name>/annotations.json --out runs/<name>/geometry
```

- 每个部位拟合：圆 / 椭圆 / 旋转矩形 / 多边形 / 主轴；给出中心、尺寸、角度、长宽比。
- 人造物：螺丝=圆柱、桨叶=平面/薄板、机臂=长方体、云台球罩=球/半球；生命体：眼球=椭球、虹膜=圆盘、唇=半椭球。
- 产物：`geometry/<id>_<label>.png`、`geometry_params.json`、`geometry_sheet.png`（总览）、`geometry_overlay.png`（整图叠加）。
- L3 必须能被重复构建：同一部位多个基元分别编号（如 `E2.1`、`E2.2`）。

### 8. 自我推测 `hypothesis.md`

- 必须在拆解前写下结构假设、不确定点、需要的查证问题；推测项在标注里标 `"hypothesis": true`。

### 9. 联网查证 `scripts/check_verification.py`

```bash
python scripts/check_verification.py --file runs/<name>/verification.json --out runs/<name>/verification_check.json
```

- 必须实际执行 WebSearch/WebFetch：查解剖结构、功能实现、结构合理性、建模拆件惯例、色彩常识。
- 每条结论给 `status` 与 `sources`；无资料写 `no_data` + 说明；有任何 `refuted` 必须回改线稿/标注并记 `modifications`。
- 出现"我觉得没问题 / 应该没问题 / 无需查证"等自我肯定，直接 `pass: false`。
- 规范见 `references/verification-spec.md`。

### 10. 一致性校验与返工 `scripts/verify_consistency.py`

```bash
python scripts/verify_consistency.py --original runs/<name>/lineart/01_original_subject.png \
  --lineart runs/<name>/lineart/02_lineart.png --abstract runs/<name>/lineart/02c_lineart_abstract.png \
  --abstract-report runs/<name>/lineart/abstract_report.json \
  --annotated runs/<name>/annotate/03_annotated_with_legend.png \
  --annotations runs/<name>/annotations.json --out runs/<name>/verify_report.json
```

阈值：边缘召回 ≥ 0.90；墨线密度 0.02–0.35；掩码外残留 ≤ 0.02；标注后线稿可见性 ≥ 0.90；标签碰撞 = 0；
结构线稿再校验：线密度 0.003–0.15、结构线锚定率 ≥ 0.98（不得自己长线）、`abstract_report.pass = true`。

不通过时脚本给出返工参数（`--detail`、`--threshold`、标注位置调整），返工后重跑本步。

### 11. 交付打包 `scripts/mobile_layout.py` → `scripts/package_output.py`

```bash
python scripts/mobile_layout.py --run-dir runs/<name> --out runs/<name>/mobile
python scripts/package_output.py --run-dir runs/<name> --out output/<name>
```

- 手机竖版与大图**同时输出**：`mobile_layout.py` 除 `03b_mobile_p*.png` 外，会把大图 `03_annotated_with_legend.png` 一并复制到 mobile 目录；打包时两套都在交付包里。
- 手机竖版：1080×1440，按原生分辨率重排局部图，禁止放大糊图；封面 + 每个 L1 一页 + 索引页。
- 打包前强制校验 `verification_check.pass`、`verify_report.pass`、标注碰撞为 0、色彩报告与几何参数存在、`abstract_report.pass` 为 true；任一失败拒绝打包。
- 交付清单：`00_selected_frame.jpg`、`01_original_subject.png`、`02_lineart.png`、`02c_lineart_abstract.png`、`02b_lineart_color.png`、`03_annotated_with_legend.png`、`03b_mobile_p*.png`、`04_description.md`、`05_compare.png`、`abstract_report.json`、`abstract_paths.json`、`parts/`、`geometry/`、`color/`、`manifest.json`。

## 最短执行路径

```bash
python scripts/env_check.py --model-name "<model>" --declare-video no --out runs/x/env.json
python scripts/lineart.py --image input.jpg --out runs/x/lineart --detail high
python scripts/abstract_lineart.py --subject runs/x/lineart/01_original_subject.png --lineart runs/x/lineart/02_lineart.png --lineart-gray runs/x/lineart/02_lineart_gray.png --mask runs/x/lineart/02_mask.png --out runs/x/lineart
python scripts/grid_preview.py --image runs/x/lineart/01_original_subject.png --out runs/x/grid.png
# 写 annotations.json → hypothesis.md → 逐级标注
python scripts/annotate.py --original runs/x/lineart/01_original_subject.png --lineart runs/x/lineart/02c_lineart_abstract.png --annotations runs/x/annotations.json --type creature --out runs/x/annotate
python scripts/color_analyze.py --image runs/x/lineart/01_original_subject.png --lineart runs/x/lineart/02c_lineart_abstract.png --annotations runs/x/annotations.json --out runs/x/color
python scripts/geometry.py --lineart runs/x/lineart/02c_lineart_abstract.png --annotations runs/x/annotations.json --out runs/x/geometry
python scripts/check_verification.py --file runs/x/verification.json --out runs/x/verification_check.json
python scripts/verify_consistency.py --original runs/x/lineart/01_original_subject.png --lineart runs/x/lineart/02_lineart.png --abstract runs/x/lineart/02c_lineart_abstract.png --abstract-report runs/x/lineart/abstract_report.json --annotated runs/x/annotate/03_annotated_with_legend.png --annotations runs/x/annotations.json --out runs/x/verify_report.json
python scripts/mobile_layout.py --run-dir runs/x --out runs/x/mobile
python scripts/package_output.py --run-dir runs/x --out output/x
```

## 依赖

- Python 3.10–3.12（3.14 暂无 opencv 轮子），`opencv-python`、`numpy`、`Pillow`。
- 结构线稿的骨架化优先用 `opencv-contrib-python` 的 `cv2.ximgproc.thinning`；没装时自动回退形态学骨架，结果略糙但不报错。
- ffmpeg 可选：缺失时用 `imageio-ffmpeg` 内置二进制或 OpenCV 解码。
- CJK 字体：Windows 用微软雅黑/黑体，Linux 用 Noto Sans CJK；也可用 `LINEART_FONT` 指定字体文件。

## 交付纪律

- 所有产物放进 `runs/<name>/`，最终打包到 `output/<name>/`。
- 数字与阈值写进报告，不口述"已通过"。
- 推测永远与查证结论分开标注。

