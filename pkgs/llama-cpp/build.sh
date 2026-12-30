# One program, llama-server, with its CPU and Vulkan backends linked in. Left out: plugins (the patch, and
# no GGML_BACKEND_DL), the HTTPS client that downloads models, subprocesses (router mode and
# the shell tool), the RPC backend, the web UI and its prebuilt download. What it still has
# behind flags, its file tools under --tools for one, `writ serve` does not turn on. A model
# is untrusted input to a C++ parser, so the build turns on what catches a bad index or copy.
mkdir -p /tmp/src /tmp/shaderc/third_party/glslang /tmp/shaderc/third_party/spirv-tools /tmp/shaderc/third_party/spirv-headers /out/bin /out/share/doc/llama-cpp
cd /tmp/src
tar -xzf "$SRC/llama.cpp-$VERSION.tar.gz" --no-same-owner --strip-components=1
patch -p1 <"$FILES/patches/0001-no-plugins-from-a-path.patch"
# Since PR #33639 ggml-vulkan compiles Vulkan shaders on demand with a statically linked shaderc.
# Populate GGML_VULKAN_SHADERC_SOURCE_DIR from the pinned sources so the netless build fetches nothing.
tar -xzf "$SRC/shaderc-b64fd42c.tar.gz" --no-same-owner --strip-components=1 -C /tmp/shaderc
tar -xzf "$SRC/glslang-e1b562a8.tar.gz" --no-same-owner --strip-components=1 -C /tmp/shaderc/third_party/glslang
tar -xzf "$SRC/spirv-tools-ef96ed76.tar.gz" --no-same-owner --strip-components=1 -C /tmp/shaderc/third_party/spirv-tools
tar -xzf "$SRC/spirv-headers-04fd3caa.tar.gz" --no-same-owner --strip-components=1 -C /tmp/shaderc/third_party/spirv-headers
hard='-D_FORTIFY_SOURCE=3 -fstack-protector-strong -fstack-clash-protection -fcf-protection'
cmake -S . -B build -DCMAKE_BUILD_TYPE=Release -DBUILD_SHARED_LIBS=OFF \
	-DCMAKE_POSITION_INDEPENDENT_CODE=ON \
	-DCMAKE_C_FLAGS="$hard" -DCMAKE_CXX_FLAGS="$hard -D_GLIBCXX_ASSERTIONS" \
	-DLLAMA_BUILD_NUMBER="${VERSION#b}" -DLLAMA_BUILD_COMMIT=4aec117 \
	-DLLAMA_BUILD_TESTS=OFF -DLLAMA_BUILD_EXAMPLES=OFF -DLLAMA_BUILD_TOOLS=ON -DLLAMA_BUILD_SERVER=ON \
	-DLLAMA_BUILD_APP=OFF -DLLAMA_BUILD_UI=OFF -DLLAMA_USE_PREBUILT_UI=OFF -DLLAMA_CONNECT=OFF \
	-DLLAMA_OPENSSL=OFF -DLLAMA_SUBPROCESS=OFF \
	-DGGML_BACKEND_DL=OFF -DGGML_RPC=OFF -DGGML_OPENMP=OFF -DGGML_CCACHE=OFF \
	-DGGML_NATIVE=OFF -DGGML_AVX=ON -DGGML_AVX2=ON -DGGML_BMI2=ON -DGGML_FMA=ON -DGGML_F16C=ON \
	-DGGML_VULKAN=ON -DGGML_VULKAN_SHADERC_SOURCE_DIR=/tmp/shaderc \
	-DCMAKE_PREFIX_PATH='/oath/store/pkg/vulkan-headers/live;/oath/store/pkg/vulkan-loader/live'
cmake --build build -j"$JOBS" --target llama-server
cp build/bin/llama-server /out/bin/
strip /out/bin/llama-server
cp LICENSE /out/share/doc/llama-cpp/LICENSE
cp licenses/LICENSE-jsonhpp /out/share/doc/llama-cpp/
cp vendor/cpp-httplib/LICENSE /out/share/doc/llama-cpp/LICENSE-httplib
cp vendor/hash/xxhash/LICENSE /out/share/doc/llama-cpp/LICENSE-xxhash
cp vendor/hash/sha256/LICENSE /out/share/doc/llama-cpp/LICENSE-sha256
cp vendor/hash/rotate-bits/LICENSE.md /out/share/doc/llama-cpp/LICENSE-rotate-bits
cp /tmp/shaderc/LICENSE /out/share/doc/llama-cpp/LICENSE-shaderc
cp /tmp/shaderc/third_party/glslang/LICENSE.txt /out/share/doc/llama-cpp/LICENSE-glslang
cp /tmp/shaderc/third_party/spirv-tools/LICENSE /out/share/doc/llama-cpp/LICENSE-spirv-tools
cp /tmp/shaderc/third_party/spirv-headers/LICENSE /out/share/doc/llama-cpp/LICENSE-spirv-headers

/out/bin/llama-server --version 2>&1 | grep -q "(build ${VERSION#b}, commit 4aec117)"
grep -q ggml_vulkan /out/bin/llama-server
# Nothing is loaded from the current directory, or from where the environment says.
# --list-devices looks for plugins as a model's load does, and an unpatched build loads this.
mkdir /tmp/plant
cd /tmp/plant
echo 'int close(int); int open(const char *, int, ...);
__attribute__((constructor)) static void f(void) { close(open("/tmp/plant/loaded", 0101, 0644)); }' >p.c
cc -shared -fPIC p.c -o libggml-cpu-plant.so
/out/bin/llama-server --list-devices >/dev/null 2>&1
GGML_BACKEND_PATH=/tmp/plant/libggml-cpu-plant.so /out/bin/llama-server --list-devices >/dev/null 2>&1
[ ! -e /tmp/plant/loaded ]
