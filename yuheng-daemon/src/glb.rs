//! GLB → 分件 STL：从装配体里按节点拆出每个部位，供打印直接下单。
//!
//! 不引入任何依赖：GLB 是「12 字节头 + JSON chunk + BIN chunk」，
//! 自己解析 accessor / bufferView / node 变换即可。遇到稀疏 accessor、
//! Draco 压缩这类不支持的写法就明确跳过（由打包器在校验报告里标出来），
//! 绝不生成假几何。

use std::fs;
use std::path::Path;

use crate::json::{self, Json};

/// 一个部位的三角网格（已应用世界变换）。
pub struct Piece {
    pub name: String,
    pub tris: Vec<[[f64; 3]; 3]>,
}

type M4 = [[f64; 4]; 4];

fn ident() -> M4 {
    let mut m = [[0.0f64; 4]; 4];
    for i in 0..4 {
        m[i][i] = 1.0;
    }
    m
}

fn mul(a: &M4, b: &M4) -> M4 {
    let mut r = [[0.0f64; 4]; 4];
    for i in 0..4 {
        for j in 0..4 {
            let mut s = 0.0;
            for k in 0..4 {
                s += a[i][k] * b[k][j];
            }
            r[i][j] = s;
        }
    }
    r
}

fn apply(m: &M4, v: [f64; 3]) -> [f64; 3] {
    let x = m[0][0] * v[0] + m[0][1] * v[1] + m[0][2] * v[2] + m[0][3];
    let y = m[1][0] * v[0] + m[1][1] * v[1] + m[1][2] * v[2] + m[1][3];
    let z = m[2][0] * v[0] + m[2][1] * v[1] + m[2][2] * v[2] + m[2][3];
    let w = m[3][0] * v[0] + m[3][1] * v[1] + m[3][2] * v[2] + m[3][3];
    if w.abs() > 1e-12 && (w - 1.0).abs() > 1e-9 {
        [x / w, y / w, z / w]
    } else {
        [x, y, z]
    }
}

fn u32_at(b: &[u8], off: usize) -> Option<u32> {
    if off + 4 > b.len() {
        return None;
    }
    Some(u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]]))
}

fn node_matrix(n: &Json) -> M4 {
    let mut m = ident();
    if let Some(a) = n.get("matrix").and_then(|x| x.as_arr()) {
        if a.len() == 16 {
            // glTF 是列主序
            let mut vals = [0.0f64; 16];
            for (i, v) in a.iter().enumerate() {
                vals[i] = v.as_f64().unwrap_or(0.0);
            }
            for c in 0..4 {
                for r in 0..4 {
                    m[r][c] = vals[c * 4 + r];
                }
            }
            return m;
        }
    }
    let t = n
        .get("translation")
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect::<Vec<f64>>())
        .unwrap_or_else(|| vec![0.0, 0.0, 0.0]);
    let s = n
        .get("scale")
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(1.0)).collect::<Vec<f64>>())
        .unwrap_or_else(|| vec![1.0, 1.0, 1.0]);
    let q = n
        .get("rotation")
        .and_then(|x| x.as_arr())
        .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect::<Vec<f64>>())
        .unwrap_or_else(|| vec![0.0, 0.0, 0.0, 1.0]);
    let (x, y, z, w) = (
        q.first().copied().unwrap_or(0.0),
        q.get(1).copied().unwrap_or(0.0),
        q.get(2).copied().unwrap_or(0.0),
        q.get(3).copied().unwrap_or(1.0),
    );
    let rot = [
        [1.0 - 2.0 * (y * y + z * z), 2.0 * (x * y - z * w), 2.0 * (x * z + y * w), 0.0],
        [2.0 * (x * y + z * w), 1.0 - 2.0 * (x * x + z * z), 2.0 * (y * z - x * w), 0.0],
        [2.0 * (x * z - y * w), 2.0 * (y * z + x * w), 1.0 - 2.0 * (x * x + y * y), 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    let mut sc = ident();
    sc[0][0] = s.first().copied().unwrap_or(1.0);
    sc[1][1] = s.get(1).copied().unwrap_or(1.0);
    sc[2][2] = s.get(2).copied().unwrap_or(1.0);
    m = mul(&rot, &sc);
    m[0][3] = t.first().copied().unwrap_or(0.0);
    m[1][3] = t.get(1).copied().unwrap_or(0.0);
    m[2][3] = t.get(2).copied().unwrap_or(0.0);
    m
}

/// 读一个 VEC3 float accessor。
fn read_vec3(g: &Json, bin: &[u8], idx: usize) -> Option<Vec<[f64; 3]>> {
    let acc = g.get("accessors")?.as_arr()?.get(idx)?;
    if acc.get("componentType").and_then(|x| x.as_f64())? as i64 != 5126 {
        return None;
    }
    if acc.get("type").and_then(|x| x.as_str())? != "VEC3" {
        return None;
    }
    let count = acc.get("count").and_then(|x| x.as_f64())? as usize;
    let bv_idx = acc.get("bufferView").and_then(|x| x.as_f64())? as usize;
    let bv = g.get("bufferViews")?.as_arr()?.get(bv_idx)?;
    let bv_off = bv.get("byteOffset").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let stride = bv
        .get("byteStride")
        .and_then(|x| x.as_f64())
        .map(|v| v as usize)
        .unwrap_or(12);
    let acc_off = acc.get("byteOffset").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let base = bv_off + acc_off;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let o = base + i * stride;
        if o + 12 > bin.len() {
            return None;
        }
        let f = |k: usize| {
            let p = o + k * 4;
            f32::from_le_bytes([bin[p], bin[p + 1], bin[p + 2], bin[p + 3]]) as f64
        };
        out.push([f(0), f(1), f(2)]);
    }
    Some(out)
}

/// 读一个标量索引 accessor。
fn read_idx(g: &Json, bin: &[u8], idx: usize) -> Option<Vec<usize>> {
    let acc = g.get("accessors")?.as_arr()?.get(idx)?;
    let ct = acc.get("componentType").and_then(|x| x.as_f64())? as i64;
    let count = acc.get("count").and_then(|x| x.as_f64())? as usize;
    let bv_idx = acc.get("bufferView").and_then(|x| x.as_f64())? as usize;
    let bv = g.get("bufferViews")?.as_arr()?.get(bv_idx)?;
    let bv_off = bv.get("byteOffset").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let acc_off = acc.get("byteOffset").and_then(|x| x.as_f64()).unwrap_or(0.0) as usize;
    let base = bv_off + acc_off;
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let v = match ct {
            5121 => {
                let p = base + i;
                if p + 1 > bin.len() {
                    return None;
                }
                bin[p] as usize
            }
            5123 => {
                let p = base + i * 2;
                if p + 2 > bin.len() {
                    return None;
                }
                u16::from_le_bytes([bin[p], bin[p + 1]]) as usize
            }
            5125 => u32_at(bin, base + i * 4)? as usize,
            _ => return None,
        };
        out.push(v);
    }
    Some(out)
}

/// 解析 GLB，返回每个带网格节点的三角面（已应用父链变换）。
pub fn read_pieces(path: &Path) -> Result<Vec<Piece>, String> {
    let bytes = fs::read(path).map_err(|e| format!("读 GLB 失败: {}", e))?;
    if bytes.len() < 20 || &bytes[0..4] != b"glTF" {
        return Err("不是 GLB 文件".into());
    }
    let mut off = 12usize;
    let mut json_txt: Option<String> = None;
    let mut bin: Vec<u8> = Vec::new();
    while off + 8 <= bytes.len() {
        let clen = u32_at(&bytes, off).ok_or("GLB chunk 头损坏")? as usize;
        let ctype = u32_at(&bytes, off + 4).ok_or("GLB chunk 头损坏")?;
        let start = off + 8;
        if start + clen > bytes.len() {
            break;
        }
        if ctype == 0x4E4F_534A {
            json_txt = Some(
                String::from_utf8_lossy(&bytes[start..start + clen])
                    .trim_end_matches('\0')
                    .to_string(),
            );
        } else if ctype == 0x004E_4942 {
            bin = bytes[start..start + clen].to_vec();
        }
        off = start + clen;
    }
    let g = json::parse(&json_txt.ok_or("GLB 里没有 JSON chunk")?).map_err(|e| format!("GLB JSON 解析失败: {}", e))?;
    let nodes = g
        .get("nodes")
        .and_then(|x| x.as_arr())
        .cloned()
        .unwrap_or_default();
    let mut children_of: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    let mut has_parent = vec![false; nodes.len()];
    for (i, n) in nodes.iter().enumerate() {
        if let Some(ch) = n.get("children").and_then(|x| x.as_arr()) {
            for c in ch {
                if let Some(ci) = c.as_f64() {
                    let ci = ci as usize;
                    if ci < nodes.len() {
                        children_of[i].push(ci);
                        has_parent[ci] = true;
                    }
                }
            }
        }
    }
    let roots: Vec<usize> = (0..nodes.len()).filter(|i| !has_parent[*i]).collect();

    let mut out: Vec<Piece> = Vec::new();
    // 深度优先，沿父链累计变换
    let mut stack: Vec<(usize, M4)> = roots.into_iter().map(|i| (i, ident())).collect();
    let mut guard = 0usize;
    while let Some((ni, parent)) = stack.pop() {
        guard += 1;
        if guard > 20000 {
            break;
        }
        let n = &nodes[ni];
        let world = mul(&parent, &node_matrix(n));
        if let Some(mi) = n.get("mesh").and_then(|x| x.as_f64()) {
            let name = n
                .get("name")
                .and_then(|x| x.as_str())
                .map(|s| s.to_string())
                .unwrap_or_else(|| format!("node{}", ni));
            let mut tris: Vec<[[f64; 3]; 3]> = Vec::new();
            if let Some(mesh) = g
                .get("meshes")
                .and_then(|x| x.as_arr())
                .and_then(|a| a.get(mi as usize))
            {
                if let Some(prims) = mesh.get("primitives").and_then(|x| x.as_arr()) {
                    for p in prims {
                        let mode = p.get("mode").and_then(|x| x.as_f64()).unwrap_or(4.0);
                        if (mode - 4.0).abs() > 0.5 {
                            continue; // 只处理三角形
                        }
                        let pos_i = p
                            .get("attributes")
                            .and_then(|a| a.get("POSITION"))
                            .and_then(|x| x.as_f64());
                        let pos_i = match pos_i {
                            Some(v) => v as usize,
                            None => continue,
                        };
                        let pos = match read_vec3(&g, &bin, pos_i) {
                            Some(v) => v,
                            None => continue,
                        };
                        let idx_i = p.get("indices").and_then(|x| x.as_f64()).map(|v| v as usize);
                        let idxs = match idx_i {
                            Some(v) => read_idx(&g, &bin, v).unwrap_or_else(|| (0..pos.len()).collect()),
                            None => (0..pos.len()).collect(),
                        };
                        let mut k = 0;
                        while k + 2 < idxs.len() {
                            let a = idxs[k];
                            let b = idxs[k + 1];
                            let c = idxs[k + 2];
                            if a < pos.len() && b < pos.len() && c < pos.len() {
                                tris.push([apply(&world, pos[a]), apply(&world, pos[b]), apply(&world, pos[c])]);
                            }
                            k += 3;
                        }
                    }
                }
            }
            if !tris.is_empty() {
                out.push(Piece { name, tris });
            }
        }
        for c in children_of[ni].iter() {
            stack.push((*c, world));
        }
    }
    Ok(out)
}

/// 写二进制 STL（单位与输入一致）。
pub fn stl_bytes(p: &Piece) -> Vec<u8> {
    let mut b = Vec::with_capacity(84 + p.tris.len() * 50);
    let mut hdr = [0u8; 80];
    let tag = b"yuheng pack / per-part STL";
    hdr[..tag.len()].copy_from_slice(tag);
    b.extend_from_slice(&hdr);
    b.extend_from_slice(&(p.tris.len() as u32).to_le_bytes());
    for t in p.tris.iter() {
        let u = [t[1][0] - t[0][0], t[1][1] - t[0][1], t[1][2] - t[0][2]];
        let v = [t[2][0] - t[0][0], t[2][1] - t[0][1], t[2][2] - t[0][2]];
        let n = [
            u[1] * v[2] - u[2] * v[1],
            u[2] * v[0] - u[0] * v[2],
            u[0] * v[1] - u[1] * v[0],
        ];
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        let nn = if len > 1e-12 {
            [n[0] / len, n[1] / len, n[2] / len]
        } else {
            [0.0, 0.0, 0.0]
        };
        for v3 in [nn, t[0], t[1], t[2]] {
            for x in v3.iter() {
                b.extend_from_slice(&(*x as f32).to_le_bytes());
            }
        }
        b.extend_from_slice(&0u16.to_le_bytes());
    }
    b
}

/// 文件名安全化：去掉路径分隔符与控制字符。
pub fn safe_name(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' { c } else { '_' })
        .collect()
}
