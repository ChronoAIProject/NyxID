#!/bin/sh
# Check the rules module compiled by nyxid-code-mode. Verus supplies its own vstd and Z3.
set -eu
cd "$(dirname "$0")/.."

version=0.2026.12.20.7c69201
case "$(uname -s)-$(uname -m)" in
	Linux-x86_64) platform=x86-linux; sum=eadaef1792343e7bb8c220d63411d228d898085f5a66bca79e15754cf443b365 ;;
	Linux-aarch64) platform=arm64-linux; sum=56a7e8e065e86b8fb0532f5543c7290061f8c86b0788d15df8b6a8b1f22bb8aa ;;
	Darwin-x86_64) platform=x86-macos; sum=0b9bceedafd35b5965216d9f4fa5e488e4e2fa2c9048e2c5293add2d9e68843a ;;
	Darwin-arm64) platform=arm64-macos; sum=2b4d17369c8e8e19d20455cda8ac057685c0f0735483ea964f99f4c7ba56627c ;;
	*) echo "Verus needs Linux or macOS on x86_64 or arm64" >&2; exit 1 ;;
esac

# Verus uses this Rust toolchain. CI installs it before verification.
export RUSTUP_TOOLCHAIN=1.100.1
rustc --version
mkdir -p target
work=$(mktemp -d target/verus.XXXXXXXX)
trap 'rm -rf "$work"' EXIT
url=https://github.com/verus-lang/verus/releases/download/release/$version
curl --proto '=https' -fsSL --retry 3 "$url/verus-$version-$platform.zip" -o "$work/verus.zip"
printf '%s  %s\n' "$sum" "$work/verus.zip" | shasum -a 256 -c -
unzip -q "$work/verus.zip" -d "$work"

"$work/verus-$platform/verus" --crate-type lib --crate-name code_rules --edition 2024 \
	--no-cheating --output-json crates/nyxid-code-mode/src/rules/mod.rs >"$work/results.json"
python3 scripts/check_code_mode_proofs.py "$work/results.json"
