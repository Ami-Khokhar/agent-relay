#!/bin/sh
# Download the pinned TLC + Java used by this skill, without sudo.
# Pinned for macOS on Apple silicon. On another host, set JAVA_HOME to a
# Java 17+ runtime and TLA2TOOLS_JAR to a tla2tools.jar, then skip this script.
set -eu

cache="${RELAY_FORMAL_CACHE:-$HOME/.cache/relay-formal}"
jar_url="https://github.com/tlaplus/tlaplus/releases/download/v1.7.4/tla2tools.jar"
jar_sha="936a262061c914694dfd669a543be24573c45d5aa0ff20a8b96b23d01e050e88"
jdk_url="https://github.com/adoptium/temurin17-binaries/releases/download/jdk-17.0.21.1%2B2/OpenJDK17U-jdk_aarch64_mac_hotspot_17.0.21.1_2.tar.gz"
jdk_sha="2a88ccb044a8fb00957be93245da6357c11b55717511509d147cbcc5d93b2109"
jdk_dir="jdk-17.0.21.1+2"

sha256() {
    if command -v shasum >/dev/null 2>&1; then shasum -a 256 "$1" | awk '{print $1}'
    else sha256sum "$1" | awk '{print $1}'; fi
}

check() {
    got=$(sha256 "$1")
    [ "$got" = "$2" ] || { echo "checksum mismatch for $1: $got != $2" >&2; exit 1; }
}

os=$(uname -s)
arch=$(uname -m)
if [ "$os" != "Darwin" ] || [ "$arch" != "arm64" ]; then
    echo "This installer pins macOS/arm64 only (got $os/$arch)." >&2
    echo "Set JAVA_HOME to a Java 17+ tree and TLA2TOOLS_JAR to a tla2tools.jar," >&2
    echo "then use scripts/tlc.sh directly." >&2
    exit 2
fi

mkdir -p "$cache"
cd "$cache"

if [ ! -f tla2tools.jar ]; then
    echo "downloading tla2tools.jar v1.7.4"
    curl -fsSL "$jar_url" -o tla2tools.jar.part
    check tla2tools.jar.part "$jar_sha"
    mv tla2tools.jar.part tla2tools.jar
fi

if [ ! -x "$jdk_dir/Contents/Home/bin/java" ]; then
    echo "downloading Temurin JDK $jdk_dir"
    curl -fsSL "$jdk_url" -o jdk.tar.gz.part
    check jdk.tar.gz.part "$jdk_sha"
    tar -xzf jdk.tar.gz.part
    rm -f jdk.tar.gz.part
fi

"$cache/$jdk_dir/Contents/Home/bin/java" -version
echo "ready: $cache/tla2tools.jar"
