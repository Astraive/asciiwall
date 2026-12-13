#!/usr/bin/env python3
"""Build a blinded, randomized matched-condition preference sheet for ASCII quality review.

Usage:
  preference_sheet.py make --seed N --modes density,structural,... --items id1,id2 > sheet.json
  preference_sheet.py tally --sheet sheet.json --votes votes.json

`make` gives each item an independently shuffled presentation order from a recorded seed and
emits opaque labels (A, B, ...) mapped to modes. Reviewers see only the labels; `tally` joins
anonymous votes (item -> chosen label) with the sheet and reports per-mode preference totals.
Totals are engineering evidence for the stated corpus and conditions, never a universal perceptual
score. Only the standard library is used and no votes are invented: `tally` reads the given file.
"""
import argparse
import json
import random
import string
import sys


def make(args):
    modes = args.modes.split(",")
    items = args.items.split(",")
    if len(modes) < 2 or len(modes) > len(string.ascii_uppercase):
        sys.exit("need between 2 and 26 modes")
    rng = random.Random(args.seed)
    sheet = {"seed": args.seed, "modes": modes, "items": {}}
    for item in items:
        order = modes[:]
        rng.shuffle(order)
        sheet["items"][item] = {string.ascii_uppercase[i]: mode for i, mode in enumerate(order)}
    json.dump(sheet, sys.stdout, indent=2)
    print()


def tally(args):
    with open(args.sheet, encoding="utf-8") as handle:
        sheet = json.load(handle)
    with open(args.votes, encoding="utf-8") as handle:
        votes = json.load(handle)
    totals = {mode: 0 for mode in sheet["modes"]}
    for item, label in votes.items():
        key = sheet["items"].get(item)
        if key is None or label not in key:
            sys.exit(f"invalid vote for {item!r}: {label!r}")
        totals[key[label]] += 1
    json.dump({"votes": len(votes), "totals": totals}, sys.stdout, indent=2)
    print()


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    sub = parser.add_subparsers(dest="cmd", required=True)
    make_parser = sub.add_parser("make")
    make_parser.add_argument("--seed", type=int, required=True)
    make_parser.add_argument("--modes", required=True)
    make_parser.add_argument("--items", required=True)
    make_parser.set_defaults(func=make)
    tally_parser = sub.add_parser("tally")
    tally_parser.add_argument("--sheet", required=True)
    tally_parser.add_argument("--votes", required=True)
    tally_parser.set_defaults(func=tally)
    args = parser.parse_args()
    args.func(args)


if __name__ == "__main__":
    main()
