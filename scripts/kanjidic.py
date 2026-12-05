#!/usr/bin/env python3
"""Read a jmdict-simplified KANJIDIC2 JSON release on stdin and print the kanji the viewer's reader shows, as TSV.

The first line is "# KANJIDIC2 <version>"; the others, sorted by kanji, are: kanji, on readings, kun readings,
name readings (each 、-separated), meanings ("; "-separated), stroke count, school grade, old JLPT level,
newspaper frequency rank (empty when unknown), and component tree from KanjiVG (empty when unknown).

Component tree encoding: comma-separated nodes `elem[=orig][(child1,child2)]`.

Usage: tar -xzOf kanjidic2-en-<version>.json.tgz | kanjidic.py <version> [--kanjivg kanjivg.zip] > kanji.tsv
"""
import argparse
import json
import re
import sys
import xml.etree.ElementTree as ET
import zipfile

MIN_KANJI = 10_000  # a release with far fewer is broken
MIN_TREES = 6_000
FORBIDDEN = set(",()=\t\n\r")


def clean(text):
    """No tabs or line breaks, which separate the fields."""
    return " ".join(str(text).split())


def extract_svg_tree(svg_bytes, literal):
    """Extract hierarchical component tree from a KanjiVG SVG."""
    root = ET.fromstring(svg_bytes)
    stroke_paths = next(
        (el for el in root.iter() if el.tag.endswith("g") and el.attrib.get("id", "").startswith("kvg:StrokePaths_")),
        None,
    )
    if stroke_paths is None:
        return []

    seen_parts = {}

    def kvg_attr(el, name):
        for k, v in el.attrib.items():
            if k == f"kvg:{name}" or k.endswith("}" + name):
                return v
        return None

    def walk(el, parent_elem):
        nodes = []
        for child in el:
            if not child.tag.endswith("g"):
                continue
            elem = kvg_attr(child, "element")
            orig = kvg_attr(child, "original")
            part = kvg_attr(child, "part")
            number = kvg_attr(child, "number") or ""
            if elem and len(elem) == 1 and elem not in FORBIDDEN:
                if orig and (len(orig) != 1 or orig == elem or orig in FORBIDDEN):
                    orig = None
                if elem == parent_elem and not part:
                    nodes.extend(walk(child, elem))
                    continue
                if part and (elem, number) in seen_parts:
                    target = seen_parts[(elem, number)]
                    if orig and not target["orig"]:
                        target["orig"] = orig
                    target["children"].extend(walk(child, elem))
                else:
                    node = {"elem": elem, "orig": orig, "children": []}
                    if part:
                        seen_parts[(elem, number)] = node
                    node["children"] = walk(child, elem)
                    nodes.append(node)
            else:
                nodes.extend(walk(child, parent_elem))
        return nodes

    top = walk(stroke_paths, None)
    while len(top) == 1 and top[0]["elem"] == literal and top[0]["orig"] is None:
        top = top[0]["children"]
    return top


def format_tree(nodes):
    """Encode component tree nodes into `elem[=orig][(child1,child2)]` format."""
    out = []
    for n in nodes:
        s = n["elem"]
        if n["orig"]:
            s += "=" + n["orig"]
        if n["children"]:
            s += "(" + format_tree(n["children"]) + ")"
        out.append(s)
    return ",".join(out)


def load_kanjivg(path):
    """Load KanjiVG zip and return literal -> encoded tree string."""
    trees = {}
    with zipfile.ZipFile(path) as zf:
        for name in zf.namelist():
            m = re.fullmatch(r"(?:.*/)?([0-9a-fA-F]{4,6})\.svg", name)
            if not m:
                continue
            ch = chr(int(m.group(1), 16))
            tree = extract_svg_tree(zf.read(name), ch)
            if tree:
                trees[ch] = format_tree(tree)
    return trees


def main():
    parser = argparse.ArgumentParser(description="Extract KANJIDIC2 kanji and optional KanjiVG trees to TSV")
    parser.add_argument("version")
    parser.add_argument("--kanjivg", help="Path to KanjiVG main zip")
    args = parser.parse_args()
    version = args.version

    trees = load_kanjivg(args.kanjivg) if args.kanjivg else {}
    data = json.load(sys.stdin)
    rows = {}
    tree_count = 0
    for character in data["characters"]:
        groups = (character.get("readingMeaning") or {}).get("groups", [])
        readings = [r for g in groups for r in g["readings"]]
        on = [clean(r["value"]) for r in readings if r["type"] == "ja_on"]
        kun = [clean(r["value"]) for r in readings if r["type"] == "ja_kun"]
        nanori = [clean(n) for n in (character.get("readingMeaning") or {}).get("nanori", [])]
        meanings = [clean(m["value"]) for g in groups for m in g["meanings"] if m["lang"] == "en"]
        misc = character["misc"]
        numbers = [misc["strokeCounts"][0] if misc["strokeCounts"] else None, misc["grade"], misc["jlptLevel"], misc["frequency"]]
        tree = trees.get(character["literal"], "")
        if tree:
            tree_count += 1
        rows[character["literal"]] = ["、".join(on), "、".join(kun), "、".join(nanori), "; ".join(meanings)] + [
            "" if n is None else str(n) for n in numbers
        ] + [tree]
    if len(rows) < MIN_KANJI:
        sys.exit(f"Only {len(rows)} kanji in KANJIDIC2 {version}: is the release broken?")
    if args.kanjivg and tree_count < MIN_TREES:
        sys.exit(f"Only {tree_count} kanji got KanjiVG trees: check {args.kanjivg}")
    print(f"# KANJIDIC2 {version}")
    # Sorted by code point, which is the byte order of UTF-8: the viewer finds kanji by binary search
    for literal, fields in sorted(rows.items()):
        print("\t".join([literal] + fields))
    print(f"KANJIDIC2 {version}: {len(rows)} kanji, {tree_count} with component trees", file=sys.stderr)


if __name__ == "__main__":
    main()
