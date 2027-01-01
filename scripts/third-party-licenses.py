#!/usr/bin/env python3
"""Writes THIRD-PARTY-LICENSES.txt: the licenses of everything in the released binaries.

Crates come from `cargo metadata` and the local cargo registry, the texts of the native
libraries from their repositories at the versions in fetch-native.sh. Run it whenever
Cargo.lock or fetch-native.sh changes; `freisprech --licenses` prints the result.
"""

import json
import re
import subprocess
import urllib.request
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
TARGETS = ["x86_64-unknown-linux-gnu", "x86_64-pc-windows-msvc"]
LICENSE_FILE = re.compile(r"(licen[sc]e|copying|copyright|notice|unlicense)", re.I)
RULE = "=" * 80

VERSIONS = dict(
    re.findall(r"^(ORT|GENAI|SHERPA)=(\S+)", (ROOT / "scripts/fetch-native.sh").read_text(), re.M)
)
GITHUB = "https://raw.githubusercontent.com"
# Name, license, texts. The libraries below sherpa-onnx are linked into its static archive.
NATIVE = [
    (f"ONNX Runtime {VERSIONS['ORT']}", "MIT",
     [f"{GITHUB}/microsoft/onnxruntime/v{VERSIONS['ORT']}/{f}"
      for f in ("LICENSE", "ThirdPartyNotices.txt")]),
    (f"ONNX Runtime GenAI {VERSIONS['GENAI']}", "MIT",
     [f"{GITHUB}/microsoft/onnxruntime-genai/v{VERSIONS['GENAI']}/{f}"
      for f in ("LICENSE", "ThirdPartyNotices.txt")]),
    (f"sherpa-onnx {VERSIONS['SHERPA']}", "Apache-2.0",
     [f"{GITHUB}/k2-fsa/sherpa-onnx/v{VERSIONS['SHERPA']}/LICENSE"]),
    ("kaldi-native-fbank, kaldi-native-io, kaldi-decoder, kaldi-hmm-gmm, kaldifst, "
     "simple-sentencepiece (https://github.com/csukuangfj, https://github.com/k2-fsa, "
     "https://github.com/pkufool)", "Apache-2.0",
     [f"{GITHUB}/k2-fsa/kaldifst/master/LICENSE"]),
    ("OpenFst", "Apache-2.0", [f"{GITHUB}/csukuangfj/openfst/master/COPYING"]),
    ("hclust-cpp", "BSD-2-Clause", [f"{GITHUB}/csukuangfj/hclust-cpp/master/LICENSE"]),
    ("JSON for Modern C++", "MIT", [f"{GITHUB}/nlohmann/json/develop/LICENSE.MIT"]),
    ("Eigen (https://gitlab.com/libeigen/eigen)", "MPL-2.0",
     ["https://gitlab.com/libeigen/eigen/-/raw/3.4.0/COPYING.MPL2"]),
    ("KISS FFT", "BSD-3-Clause",
     [f"{GITHUB}/mborgerding/kissfft/master/{f}" for f in ("COPYING", "LICENSES/BSD-3-Clause")]),
    ("PortAudio", "MIT", [f"{GITHUB}/PortAudio/portaudio/master/LICENSE.txt"]),
    ("utf8proc", "MIT AND Unicode", [f"{GITHUB}/JuliaStrings/utf8proc/master/LICENSE.md"]),
]


def cargo(*args):
    return subprocess.run(["cargo", *args], cwd=ROOT, check=True, capture_output=True, text=True).stdout


def crates():
    """Every crate in a release build for one of the targets."""
    used = set()
    for target in TARGETS:
        tree = cargo("tree", "--locked", "--target", target, "--features", "bundle-native",
                     "-e", "normal", "--prefix", "none", "-f", "{p}")
        used |= {tuple(line.split()[:2]) for line in tree.splitlines() if line}
    metadata = json.loads(cargo("metadata", "--locked", "--format-version", "1",
                                "--features", "bundle-native"))
    return sorted(
        (p for p in metadata["packages"]
         if (p["name"], f"v{p['version']}") in used and p["name"] != "freisprech"),
        key=lambda p: (p["name"], p["version"]),
    )


def read(path):
    return path.read_text(encoding="utf-8", errors="replace")


def fetch(url):
    with urllib.request.urlopen(url, timeout=60) as response:
        return response.read().decode("utf-8", errors="replace")


def normalized(text):
    return "\n".join(line.rstrip() for line in text.lstrip("\ufeff").splitlines()).strip("\n")


def main():
    texts = {}  # license text -> components, in order of appearance

    def add(component, text):
        components = texts.setdefault(normalized(text), [])
        if component not in components:
            components.append(component)

    overview = []
    for name, license, urls in NATIVE:
        overview.append(f"{name}: {license}")
        for url in urls:
            add(name, fetch(url))
    for package in crates():
        name = f"{package['name']} {package['version']}"
        source = package["repository"] or f"https://crates.io/crates/{package['name']}"
        overview.append(f"{name}: {package['license']} ({source})")
        folder = Path(package["manifest_path"]).parent
        files = [f for d in (folder, folder / "data") if d.is_dir() for f in sorted(d.iterdir())
                 if f.is_file() and LICENSE_FILE.match(f.name) and f.suffix != ".rs"]
        for file in files:
            add(name, read(file))
        if not files:
            authors = ", ".join(package["authors"]) or "its contributors"
            add(name, f"{name} has no license file of its own. It is licensed under "
                      f"{package['license']}, copyright {authors}; see {source}")

    parts = [
        "Freisprech contains the software listed here. The license texts follow below the list.\n"
        "Source code of every component is available at the address next to it.\n"
        "The speech models are not part of Freisprech; their licenses are in README.md.",
        "\n".join(overview),
    ]
    parts += [f"{RULE}\n{', '.join(components)}\n{RULE}\n\n{text}"
              for text, components in texts.items()]
    (ROOT / "THIRD-PARTY-LICENSES.txt").write_text("\n\n".join(parts) + "\n", encoding="utf-8")
    print(f"{len(overview)} components, {len(texts)} texts")


main()
