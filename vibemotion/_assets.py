from PIL import Image
import os, shutil

dst = 'vibemotion/assets'
os.makedirs(dst, exist_ok=True)

jobs = [
    (r'runs\drone\annotate\03_annotated_with_legend.png', 'annotated.png', 1500),
    (r'deliverables\drone3d\preview\3d_vs_artwork.png', 'vs_art.png', 1500),
    (r'deliverables\drone3d\preview\3d_iso.png', 'drone_iso.png', 1200),
    (r'deliverables\drone3d\preview\3d_sheet.png', 'drone_sheet.png', 1500),
    (r'deliverables\person3d\preview\3d_vs_artwork.png', 'person_vs.png', 1500),
    (r'deliverables\person3d\preview\3d_sheet.png', 'person_sheet.png', 1500),
    (r'deliverables\drone3d\textures\drone_normal.png', 'tex_normal.png', 512),
    (r'deliverables\drone3d\textures\drone_curvature.png', 'tex_curv.png', 512),
    (r'deliverables\drone3d\textures\drone_ao.png', 'tex_ao.png', 512),
    (r'deliverables\drone3d\textures\drone_orm.png', 'tex_orm.png', 512),
    (r'deliverables\drone3d\textures\drone_height.png', 'tex_height.png', 512),
    (r'deliverables\drone3d\textures\drone_thickness.png', 'tex_thick.png', 512),
]

for src, name, maxw in jobs:
    if not os.path.exists(src):
        print('skip', src)
        continue
    im = Image.open(src).convert('RGB')
    if im.width > maxw:
        im = im.resize((maxw, round(im.height * maxw / im.width)), Image.LANCZOS)
    im.save(os.path.join(dst, name), optimize=True)
    print(name, im.size, round(os.path.getsize(os.path.join(dst, name)) / 1024), 'KB')
