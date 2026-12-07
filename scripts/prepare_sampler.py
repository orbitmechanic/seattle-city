#!/usr/bin/env python3
"""Prepare the committed six-city sampler corpus from downloaded sources.

Inputs are the downloaded CityJSON/3DBAG/PLATEAU/Overture/Open Buildings files
in $SAMPLER_RAW (not committed). Outputs go to viewer/assets/datasets/.

The script only subsets/simplifies; it does not invent attributes. Every
output keeps its source header (transform, CRS, metadata) and is documented in
`viewer/assets/datasets/MANIFEST.json`.
"""
import csv
import gzip
import json
import math
import os
import sys

RAW = os.environ.get("SAMPLER_RAW", "/tmp/opencode/citydata")
OUT = os.path.join(os.path.dirname(__file__), "..", "viewer", "assets", "datasets")


def remap_cityjson(doc, keep_ids, out_path):
    """Keep the given CityObjects and only the vertices they reference."""
    used = {}
    vertices = []

    def add(index):
        if index not in used:
            used[index] = len(vertices)
            vertices.append(doc["vertices"][index])
        return used[index]

    def walk(value):
        if isinstance(value, list):
            if value and isinstance(value[0], int):
                return [add(v) for v in value]
            return [walk(v) for v in value]
        return value

    objects = {}
    for oid in keep_ids:
        obj = json.loads(json.dumps(doc["CityObjects"][oid]))
        if "geometry" in obj:
            for geom in obj["geometry"]:
                if "boundaries" in geom:
                    geom["boundaries"] = walk(geom["boundaries"])
        objects[oid] = obj
    out = dict(doc)
    out["CityObjects"] = objects
    out["vertices"] = vertices
    if "metadata" in out and "geographicalExtent" in out["metadata"]:
        # Extent stays the source tile extent; the subset is documented in
        # the manifest. Keeping the original CRS header is the important part.
        pass
    os.makedirs(os.path.dirname(out_path), exist_ok=True)
    with open(out_path, "w") as handle:
        json.dump(out, handle, separators=(",", ":"))
    return len(objects), len(vertices)


def object_center(obj, vertices, transform):
    xs, ys = [], []

    def walk(value):
        if isinstance(value, list):
            if value and isinstance(value[0], int):
                for index in value:
                    x, y = vertices[index][0], vertices[index][1]
                    xs.append(x * transform[0] + transform[1])
                    ys.append(y * transform[0] + transform[2])
            else:
                for item in value:
                    walk(item)

    for geom in obj.get("geometry", []):
        walk(geom.get("boundaries", []))
    if not xs:
        return None
    return (sum(xs) / len(xs), sum(ys) / len(ys))


def subset_cityjson(name, source, center_xy, count, out_name, attribution):
    if source.endswith(".gz"):
        with gzip.open(source) as handle:
            doc = json.load(handle)
    else:
        with open(source) as handle:
            doc = json.load(handle)
    scale = doc.get("transform", {}).get("scale", [0.001, 0.001, 0.001])
    translate = doc.get("transform", {}).get("translate", [0.0, 0.0, 0.0])
    transform = (scale[0], translate[0], translate[1])
    candidates = []
    for oid, obj in doc["CityObjects"].items():
        if obj.get("type") != "Building":
            continue
        center = object_center(obj, doc["vertices"], transform)
        if center is None:
            continue
        dist = (center[0] - center_xy[0]) ** 2 + (center[1] - center_xy[1]) ** 2
        candidates.append((dist, oid))
    candidates.sort()
    keep = []
    for _, oid in candidates[:count]:
        keep.append(oid)
        for child in doc["CityObjects"][oid].get("children", []):
            keep.append(child)
    n_obj, n_vert = remap_cityjson(doc, keep, os.path.join(OUT, out_name))
    print(f"{name}: {n_obj} objects / {n_vert} vertices -> {out_name}")
    return {
        "id": name,
        "file": out_name,
        "records_target": count,
        "objects": n_obj,
        "vertices": n_vert,
    }


def head_jsonl(source, out_name, count):
    lines = []
    with open(source) as handle:
        header = handle.readline()
        for line in handle:
            if len(lines) >= count:
                break
            lines.append(line)
    os.makedirs(OUT, exist_ok=True)
    with open(os.path.join(OUT, out_name), "w") as handle:
        handle.write(header)
        handle.writelines(lines)
    print(f"{source}: {len(lines)} features -> {out_name}")
    return {"file": out_name, "features": len(lines)}


def main():
    os.makedirs(OUT, exist_ok=True)
    meta = {"datasets": []}

    # 3DBAG CityJSON tiles (v20250903). Coordinates are EPSG:7415 (RD + NAP).
    # Delfshaven centre ~ (91950, 437200); The Hague centre ~ (81100, 455200).
    meta["datasets"].append(
        subset_cityjson(
            "rotterdam_delfshaven",
            os.path.join(RAW, "delfshaven.city.json.gz"),
            (90720.0, 436010.0),
            600,
            "rotterdam_delfshaven.city.json",
            "3DBAG v2025.09.03, CC BY 4.0, © 3D geoinformation TU Delft / 3DGI",
        )
    )
    meta["datasets"].append(
        subset_cityjson(
            "denhaag_centrum",
            os.path.join(RAW, "denhaag.city.json.gz"),
            (79710.0, 454010.0),
            600,
            "denhaag_centrum.city.json",
            "3DBAG v2025.09.03, CC BY 4.0, © 3D geoinformation TU Delft / 3DGI",
        )
    )

    # CityJSONSeq downloads (full tiles are small enough for Vienna/Montreal;
    # Zürich and PLATEAU Takeshiba are streamed subsets).
    meta["datasets"].append(head_jsonl(os.path.join(RAW, "Vienna.city.jsonl"), "vienna_102081.city.jsonl", 400))
    meta["datasets"].append(head_jsonl(os.path.join(RAW, "Montreal.city.jsonl"), "montreal_vm05.city.jsonl", 400))
    meta["datasets"].append(head_jsonl(os.path.join(RAW, "zurich.city.jsonl"), "zurich_altstadt.city.jsonl", 500))
    meta["datasets"].append(
        head_jsonl(
            os.path.join(RAW, "plateau_takeshiba_bldg.city.jsonl"),
            "plateau_takeshiba_bldg.city.jsonl",
            300,
        )
    )

    # Overture GeoJSON (already a bbox extract; copy as-is).
    with open(os.path.join(RAW, "overture_chicago.geojson")) as src:
        data = json.load(src)
    with open(os.path.join(OUT, "overture_chicago_loop.geojson"), "w") as dst:
        json.dump(data, dst, separators=(",", ":"))
    meta["datasets"].append(
        {"file": "overture_chicago_loop.geojson", "features": len(data["features"])}
    )

    # Open Buildings: filter the 1 km Nairobi district and convert WKT -> rings.
    rows = list(csv.DictReader(open(os.path.join(RAW, "ob_head.csv"))))
    features = []
    for row in rows:
        lat = float(row["latitude"])
        lon = float(row["longitude"])
        if not (-1.32 <= lat <= -1.26 and 36.87 <= lon <= 36.95):
            continue
        wkt = row["geometry"]
        ring = wkt[wkt.index("((") + 2 : wkt.index("))")]
        coords = []
        for pair in ring.split(","):
            x, y = pair.strip().split()
            coords.append([float(x), float(y)])
        if coords and coords[0] != coords[-1]:
            coords.append(coords[0])
        features.append(
            {
                "type": "Feature",
                "properties": {
                    "confidence": float(row["confidence"]),
                    "area_m2": float(row["area_in_meters"]),
                    "plus_code": row["full_plus_code"],
                },
                "geometry": {"type": "Polygon", "coordinates": [coords]},
            }
        )
    fc = {"type": "FeatureCollection", "features": features}
    with open(os.path.join(OUT, "open_buildings_nairobi.geojson"), "w") as handle:
        json.dump(fc, handle, separators=(",", ":"))
    meta["datasets"].append(
        {"file": "open_buildings_nairobi.geojson", "features": len(features)}
    )
    print(f"open_buildings_nairobi: {len(features)} features")

    with open(os.path.join(OUT, "prepared.json"), "w") as handle:
        json.dump(meta, handle, indent=2)


if __name__ == "__main__":
    sys.exit(main())
