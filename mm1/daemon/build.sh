#!/usr/bin/env zsh
# 活镜 mm1 · B 端守护进程全套：WASM 查看器 + NDK .so + Kotlin dex，无构建系统。
# 用法: ./build.sh [序列号]   有序列号则把产物推到 $HJDIR（默认 /data/local/tmp/hj/）。
# 只想让正在用的实例换新版本：先 ./build.sh，再 ./run.sh <序列号> <端口>（run.sh 会在重启前把 out/ 推过去，不需要给 build.sh 序列号）。
# 产物（都在 daemon/out/）: hj.dex  libhj_host.so  web/{index.html,hj.js,lil-gui.umd.min.js,viewer.wasm}
set -e
ROOT=${0:A:h:h:h}   # 先算绝对路径再 cd（相对路径调用时 cd 之后 $0 会解析错）
cd ${0:A:h}
SDK=${ANDROID_HOME:-$HOME/.local/share/mise/installs/android-sdk/latest}
AJAR=$SDK/platforms/android-35/android.jar
D8=$SDK/build-tools/35.0.0/d8
KC() { mise exec kotlin@2.4.21 -- kotlinc "$@"; }
KLIB=$(mise exec kotlin@2.4.21 -- sh -c 'dirname $(dirname $(command -v kotlinc))')/lib
mkdir -p out/web

echo "== WASM 查看器（mm1）"
(cd $ROOT && cargo build --release -p hj-mm1-viewer --target wasm32-unknown-unknown 2>&1 | tail -1)
cp $ROOT/target/wasm32-unknown-unknown/release/hj_mm1_viewer.wasm out/web/viewer.wasm
cp $ROOT/mm1/viewer/web/index.html $ROOT/mm1/viewer/web/hj.js $ROOT/mm1/viewer/web/auto.js $ROOT/mm1/viewer/web/lil-gui.umd.min.js out/web/
# 版本戳：页面左下角和 run.sh 都会显示，一眼看出跑的是不是最新构建
echo "$(date '+%m-%d %H:%M') $(git -C $ROOT rev-parse --short HEAD)$(git -C $ROOT diff --quiet HEAD -- 2>/dev/null || echo '+未提交')" > out/web/build.txt

echo "== NDK .so（aarch64）"
(cd $ROOT && ANDROID_NDK_HOME=${ANDROID_NDK_HOME:-$SDK/ndk/30.0.16248370} cargo ndk -t arm64-v8a -o mm1/host/out build --release -p hj-host 2>&1 | tail -1)
cp $ROOT/mm1/host/out/arm64-v8a/libhj_host.so out/

echo "== Kotlin → dex"
KC -jvm-target 11 -cp $AJAR -d out/classes.jar src/*.kt 2>&1 | grep -v -E "warning:|^\s|^$" || true
# d8 8.6 读不懂 Kotlin 2.4 的元数据，只是警告（产物不受影响），滤掉免得淹没真错误
$D8 --release --min-api 29 --lib $AJAR --output out out/classes.jar $KLIB/kotlin-stdlib.jar 2>&1 | grep -v -E "^\s+at |kotlin.Metadata|parsing kotlin metadata|^Info: |Kotlin metadata|Should never be called|^Warning: Unexpected error|^$" || true
[ -s out/classes.dex ]
mv out/classes.dex out/hj.dex

HD=${HJDIR:-/data/local/tmp/hj}   # 测试实例用 HJDIR=/data/local/tmp/hj-test，免得覆盖正在运行的实例的文件
if [ -n "$1" ]; then
  adb -s $1 shell "mkdir -p $HD/web"
  adb -s $1 push out/hj.dex out/libhj_host.so $HD/ >/dev/null
  adb -s $1 push out/web/. $HD/web/ >/dev/null
  echo "已推送到 $1:$HD/"
fi
ls -la out/hj.dex out/libhj_host.so out/web | grep -v "^total"
