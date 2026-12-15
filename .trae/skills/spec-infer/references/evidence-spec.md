# 证据层契约

证据层只负责「把输入变成可引用的编号」，不做解释。解释属于方案层。

## evidence.json

```json
{
  "evidence_version": "1.0",
  "source": { "kind": "video", "path": "demo.mp4", "sha256": "...", "mode": "uniform", "interval": 2.0 },
  "frames": [
    { "id": "F001", "file": "frames/F001.jpg", "t": "00:00:02.000", "time_seconds": 2.0,
      "sha256": "...", "phash": "ff00ff00ff00ff00", "width": 1080, "height": 1920, "reason": "uniform" }
  ],
  "clips": [
    { "id": "T001", "ref": "描述.md#L2-L3", "section": "体验", "text": "希望不用每次登录" }
  ],
  "observations": []
}
```

## 抽帧策略

| 模式 | 适用 | 行为 |
|---|---|---|
| `uniform` | 常规演示视频、录屏 | 每 `--interval` 秒取一帧，时间戳精确 |
| `scene` | 剪辑过的宣传片、镜头切换多 | 按场景变化取帧，时间戳来自 `showinfo` |

解码后端优先级：系统 `ffmpeg` → `imageio-ffmpeg` → `OpenCV`。三者都缺时视频输入直接 `blocking`，图片与文字不受影响。

## 去重

1. `sha256` 完全相同 → 丢弃（截图重复、暂停帧）。
2. 感知哈希汉明距离 ≤ 4 → 视为近似重复，只留一张。
3. 去重后按 `--max-frames` 均匀抽样，保证首尾都保留。

没有 Pillow 时退化为纯 `sha256` 精确去重，`env_check` 会标 `degraded`。

## 文字切块

- 按空行、Markdown 标题切块；连续列表项各自成块，避免一段里堆 10 条需求。
- 每块带 `ref`（`文件#L起-L止`）和所在 `section`，便于在方案里回指原文。
- **不做改写**：原文照录，改写发生在方案层。

## 观测卡（observations，AI 填）

```json
{
  "frame": "F002",
  "objects": ["发布按钮", "搜索框", "商品卡片"],
  "states": ["列表为空", "加载中"],
  "actions": ["点击发布 → 表单页"],
  "layout": "顶部搜索 + 双列瀑布流 + 右下悬浮按钮"
}
```

规则：

- 只写画面**能看见**的；看不见的写进方案的 `inference`，不写在观测卡里。
- 每个观测必须挂 `frame` 或 `clip` 引用，便于回溯。
- 画面与文字冲突时，不在这里裁决，写进 `spec.conflicts`。

## 帧选择原则

选帧目标是「能支撑方案里最关键的 3–5 个判断」，不是「好看」：

1. 主路径每一屏至少要有一帧。
2. 状态变化（空态/成功/失败）优先于重复列表。
3. 文字描述里提到的部件，必须有帧能对上；对不上就进 `gaps`。
4. 帧数不够时宁可少选，也不要拿重复帧凑数。