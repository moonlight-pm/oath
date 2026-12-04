# Output: libexec/blender/, blender.org's tree as it ships but for what is
# said below; bin/blender, a link to its program, which finds its files
# beside the file the link names; its desktop entry and icons in share/.
tar -xJf "$SRC/$SOURCES" --no-same-owner
d=/out/libexec/blender
v=${VERSION%.*}
py=$d/$v/python
mkdir -p /out/libexec /out/bin
mv "blender-$VERSION-linux-x64" "$d"
site=$(echo "$py"/lib/python3.*/site-packages)
python=$(echo "$py"/bin/python3.*)
[ -x "$python" ]
[ -d "$site" ]

# What cannot load on Oath goes, as in pkg:nvidia:
# - the Vulkan loader: /lib's (pkg:vulkan-loader) knows where Mesa's and
#   NVIDIA's manifests are, and this one looks in /usr/share and /etc;
# - OpenImageDenoise's devices for AMD's HIP and Intel's SYCL, and oneAPI's
#   Level Zero adapter: Oath has neither libamdhip64 nor libze_loader;
# - MaterialX's own X11 preview renderer, which needs libXt and which
#   nothing in Blender loads;
# - Python's curses: Oath's ncurses has no separate libtinfo.
rm "$d"/lib/libvulkan.so*
rm "$d"/lib/libOpenImageDenoise_device_hip.so* "$d"/lib/libOpenImageDenoise_device_sycl.so* \
	"$d"/lib/libur_adapter_level_zero_v2.so*
rm "$d"/lib/libMaterialXRenderGlsl.so* "$d"/lib/libMaterialXRenderHw.so* \
	"$site"/MaterialX/PyMaterialXRenderGlsl.*.so
rm "$py"/lib/python3.*/lib-dynload/_curses*.so
# And pip: Oath's Python ships none (R57). Blender installs an extension's
# wheels itself.
rm -r "$site"/pip "$site"/pip-*.dist-info

# The three programs name /lib64's loader (R17).
for f in "$d/blender" "$d/blender-thumbnailer" "$python"; do
	patchelf --set-interpreter /lib/ld-linux-x86-64.so.2 "$f"
done
# USD's library and its Python modules name libSM and libICE, which Oath
# does not have, and use no symbol of either (its build links all of
# CMake's X11 list): the names go.
n=0
while read -r f; do
	readelf -dW "$f" | grep -qE 'NEEDED.*\[lib(SM|ICE)\.so\.6\]' || continue
	if readelf --dyn-syms -W "$f" | awk '$7 == "UND" { print $8 }' | grep -E '^(Ice|Smc|Sms)[A-Z]'; then
		exit 1
	fi
	patchelf --remove-needed libSM.so.6 --remove-needed libICE.so.6 "$f"
	n=$((n + 1))
done < <(find "$d" -type f -name '*.so*')
[ "$n" -gt 0 ]
# MaterialX's Python modules name each other and search only Blender's lib/:
# they load because Python has loaded the others first. Beside themselves too.
for f in "$site"/MaterialX/*.so; do
	patchelf --add-rpath '$ORIGIN' "$f"
done

# The store is read-only, so Python could never keep its bytecode, and
# Blender would compile its scripts at every start (0.9 s against 0.3 s).
# Every file is compiled here, checked by nothing (-f: also the modules this
# Python has just imported; -B: it writes none of its own, which would hold
# their source's time and be stale wherever the pack is unpacked).
"$python" -I -B -m compileall -q -f --invalidation-mode unchecked-hash \
	-s /out -p "${LIVE%/}" "$d/$v/scripts" "$py/lib"
stale=$(find "$d" -name '*.pyc' -exec sh -c \
	'for f; do [ "$(head -c 5 "$f" | tail -c 1 | od -An -tu1 | tr -d " ")" = 1 ] || echo "$f"; done' sh {} +)
[ -z "$stale" ]

ln -s ../libexec/blender/blender /out/bin/blender
mkdir -p /out/share/applications /out/share/icons/hicolor/scalable/apps \
	/out/share/icons/hicolor/symbolic/apps
ln -s ../../libexec/blender/blender.desktop /out/share/applications/blender.desktop
ln -s ../../../../../libexec/blender/blender.svg /out/share/icons/hicolor/scalable/apps/blender.svg
ln -s ../../../../../libexec/blender/blender-symbolic.svg \
	/out/share/icons/hicolor/symbolic/apps/blender-symbolic.svg
[ -f /out/share/applications/blender.desktop ]
[ -f /out/share/icons/hicolor/scalable/apps/blender.svg ]
[ -f /out/share/icons/hicolor/symbolic/apps/blender-symbolic.svg ]

# The Python packages in it, for the audit (OSV knows them by name); the
# libraries are in license/license.md with their versions.
"$python" -I -B - "$VERSION" "$site" >/out/components.json <<'EOT'
import json, os, re, sys
version, site = sys.argv[1:]
out = [{"name": "blender", "version": version, "purl": f"pkg:generic/blender@{version}"}]
for e in os.listdir(site):
    m = re.fullmatch(r"(.+?)-(\d[^-]*)(-py[\d.]+)?\.(dist|egg)-info", e)
    if m:
        name = re.sub(r"[-_.]+", "-", m.group(1)).lower()
        out.append({"name": name, "version": m.group(2), "purl": f"pkg:pypi/{name}@{m.group(2)}"})
out.sort(key=lambda c: c["purl"])
print(json.dumps(out, indent=2))
EOT
grep -q '"purl": "pkg:pypi/numpy@' /out/components.json

# It starts through the link, renders the scene it opens with on the CPU
# (Cycles, Embree, OpenImageDenoise) to a picture that is not one colour,
# and its Python loads numpy, USD and MaterialX. Nothing in the tree is
# written or changed.
state() { (cd /out && find . | sort && find . -type f -print0 | sort -z | xargs -0 sha256sum) | sha256sum; }
before=$(state)
export HOME=/tmp/home
mkdir -p "$HOME"
[ "$(/out/bin/blender --version | head -1)" = "Blender $VERSION" ]
cat >/tmp/t.py <<'EOT'
import bpy
s = bpy.context.scene
s.render.engine = 'CYCLES'
s.cycles.device = 'CPU'
s.cycles.samples = 8
s.cycles.use_denoising = True
s.render.resolution_x, s.render.resolution_y = 160, 90
s.render.filepath = '/tmp/out.png'
bpy.ops.render.render(write_still=True)
import numpy
import MaterialX
from pxr import Usd
import OpenImageIO as oiio
st = oiio.ImageBufAlgo.computePixelStats(oiio.ImageBuf('/tmp/out.png'))
assert st.max[0] - st.min[0] > 0.1, (st.min, st.max)
print('rendered', numpy.__version__, MaterialX.getVersionString(), Usd.GetVersion())
EOT
/out/bin/blender -b --factory-startup --python-exit-code 1 -P /tmp/t.py | grep '^rendered '
[ -s /tmp/out.png ]
[ "$before" = "$(state)" ]
