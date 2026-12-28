#!/usr/bin/env python3
"""Expand a copied mobile performance report from stdin to its full tables on stdout."""

import sys


def expand(text):
    times = {}
    compact = False
    result = []
    for line in text.split("\n"):
        if line.startswith("Compact v1. "):
            compact = True
            continue
        prefix = "Timeline: " if line.startswith("Timeline: #,") else ""
        if not compact or not line[len(prefix):].startswith("#"):
            result.append(line)
            continue

        data, _, extra = line[len(prefix):].partition(" | ")
        fields = data.split(",")
        pairs = [part.split("=", 1) for part in extra.split(",")] if extra else []
        if fields[0] == "#":
            varying = fields
            columns = varying.copy()
            defaults = {}
            for position, value in pairs:
                number, key = position.split(".", 1)
                columns.insert(int(number) - 1, key)
                defaults[key] = value
            primary = columns[1] == "time"
            row = columns[1:]
            if not primary:
                row.insert(0, "interval_end_UTC")
        else:
            if len(fields) != len(varying) or any(k not in defaults for k, _ in pairs):
                raise ValueError("Invalid performance row")
            values = dict(defaults)
            values.update(zip(varying, fields))
            values.update(pairs)
            row = [values[key] for key in columns[1:]]
            if primary:
                times[fields[0]] = values["time"]
            else:
                row.insert(0, times[fields[0]])
        result.append(prefix + ",".join(row))
    return "\n".join(result)


if __name__ == "__main__":
    sys.stdout.write(expand(sys.stdin.read()))
