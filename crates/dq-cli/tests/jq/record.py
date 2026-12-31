#!/usr/bin/env python3
"""Record what jq 1.8.2 does, for the tests of `dq jq` to compare with.

    python3 record.py [JQ]

writes, beside this script:

    calls.json     the calls of the table below, each with the stdout, stderr
                   and exit code of jq
    upstream.json  the same for every case of jq's own tests in `upstream/`

The tests (`cli_jq.rs`) read the two files and need no jq. Record again after a
change of the table or of `upstream/`, and read the difference. Runs on macOS
and Linux; Python's standard library is all it needs.
"""

import json
import os
import pathlib
import random
import shutil
import subprocess
import sys
import tempfile
from concurrent.futures import ThreadPoolExecutor

HERE = pathlib.Path(__file__).resolve().parent
# As a path: a call runs without PATH, and would find another jq by its name.
JQ = shutil.which(sys.argv[1] if len(sys.argv) > 1 else "jq") or sys.exit("record.py: no jq")
VERSION = "jq-1.8.2"

# The whole environment of a call. HOME is the directory the call runs in.
# `cli_jq.rs` sets the same.
ENV = {"LC_ALL": "C", "PAGER": "less", "TZ": "UTC"}

CALLS = []


def calls(group, *rows, **common):
    """Add `rows` to `group`. A row is a list of arguments, or a pair of it and
    what the call has besides:

    stdin  what the call reads
    files  name -> contents; None makes a directory
    env    variables added to ENV
    unix   not run on Windows
    start  only the first line of these streams counts ("stdout", "stderr")
    """
    for row in rows:
        args, more = row if isinstance(row, tuple) else (row, {})
        CALLS.append({"group": group, "args": args, **common, **more})


def on(stdin, *args, **more):
    """A row that reads `stdin`."""
    return (list(args), {"stdin": stdin, **more})


DOC = '{"b":[1,{"c":null}],"a":"x\\ty"}\n'
THREE = "1\n2\n3\n"
TWO = '{"n":10}\n{"n":11,"l":["a",true]}\n'
AB = {"a.json": '{"n":1}\n{"n":2}\n', "b.json": '{"n":3}\n'}
ODD = {"--odd.json": '"odd"\n', "-x.json": '"x"\n', "a.json": '"a"\n'}

# --- options, one at a time and joined ---------------------------------------

calls(
    "options",
    on(DOC),
    on(DOC, "."),
    on(DOC, "-c", "."),
    on(DOC, "--compact-output", "."),
    on(DOC, "-r", ".a"),
    on(DOC, "--raw-output", ".a, .b"),
    on(DOC, "-j", ".a, .b, .a"),
    on(DOC, "--join-output", ".a, .a"),
    on(DOC, "-a", '.a + "é😀"'),
    on(DOC, "--ascii-output", '.a + "é😀"'),
    on(DOC, "-S", "."),
    on(DOC, "--sort-keys", "-c", "."),
    on(DOC, "-M", "."),
    on(DOC, "--monochrome-output", "."),
    on(DOC, "--tab", "."),
    on(DOC, "--indent", "0", "."),
    on(DOC, "--indent", "1", "."),
    on(DOC, "--indent", "3", "."),
    on(DOC, "--indent", "7", "."),
    on(DOC, "--indent", "8", "."),
    on(DOC, "--indent", "-1", "."),
    on(DOC, "--indent", "-2", "."),
    on(DOC, "--indent", "x", "."),
    on(DOC, "--indent", "2x", "."),
    on(DOC, "--indent", "", "."),
    on(DOC, "--indent", " 2", "."),
    on(DOC, ".", "--indent"),
    on(DOC, "--unbuffered", "-c", "."),
    on(DOC, "-b", "-c", "."),
    on(DOC, "--binary", "-c", "."),
    on(THREE, "-s", "."),
    on(THREE, "--slurp", "-c", "."),
    ["-n", "."],
    ["--null-input", "1"],
    on("a\nb\n", "-R", "."),
    on("a\nb\n", "--raw-input", "."),
    on("[]", "--seq", "."),
    on(DOC, "--stream", "-c", "."),
    on(DOC, "--stream-errors", "-c", "."),
    on("null", "-e", "."),
    on("null", "--exit-status", "."),
    on("[]", "--raw-output0", "1, \"a\""),
    # The last of the options about the layout wins.
    on(DOC, "-c", "--tab", "."),
    on(DOC, "--tab", "-c", "."),
    on(DOC, "-c", "--indent", "3", "."),
    on(DOC, "--indent", "3", "-c", "."),
    on(DOC, "--indent", "3", "--tab", "."),
    on(DOC, "--tab", "--indent", "3", "."),
    on(DOC, "--tab", "--indent", "0", "."),
    # Joined.
    on(DOC, "-rc", ".a, .b"),
    on(DOC, "-cr", ".a, .b"),
    ["-nr", '"a\tb"'],
    ["-nrc", '"a", [1]'],
    ["-nn", "42"],
    on(DOC, "-Sc", "."),
    on(DOC, "-cS", "."),
    on("a\n", "-Rr", "."),
    on("a\nb\n", "-Rs", "."),
    on("a\nb\n", "-sR", "."),
    ["-ne", "null"],
    ["-L.", "-n", "1"],
    ["-nL.", "1"],
    ["-nL", ".", "1"],
    # After the program, after the files, between them.
    on(DOC, ".b", "-c"),
    (["-c", ".", "a.json", "-S", "b.json", "--tab"], {"files": AB}),
    ([".", "a.json", "-c"], {"files": AB}),
    (["-s", "a.json", "b.json", "-c"], {"files": {**AB, "a.json": "1"}}),
    # -- ends the options; the program and the files may still follow it.
    (["-c", "--", ".", "-x.json"], {"files": ODD}),
    (["-c", ".", "--", "--odd.json", "a.json"], {"files": ODD}),
    (["-c", "--", "-1", "a.json"], {"files": ODD}),
    (["-n", "--", "1", "--"], {}),
    ["-n", "--args", "--", "$ARGS.positional", "-r", "--"],
    ["-rn", "--args", "1", "--", "$ARGS.positional[0]", "bar"],
    on(DOC, "--"),
    # `-` alone is a name: the program first, then stdin as a file.
    on(DOC, "-c", ".", "-"),
    on(DOC, "-"),
    (["-c", ".", "a.json", "-", "b.json"], {"files": AB, "stdin": "0\n"}),
    # Wrong.
    on(DOC, "--foo", "."),
    on(DOC, ".", "--foo"),
    on(DOC, "-z", "."),
    on(DOC, "-rz", "."),
    on(DOC, "-cfoo", "."),
    on(DOC, "--foo=1", "."),
    on(DOC, "--indent=3", "."),
    on(DOC, "--compact", "."),
    on(DOC, "-L"),
    on(DOC, ".", "missing.json"),
    # Help and version end the reading of the options.
    (["-h"], {"start": ["stdout"]}),
    (["--help"], {"start": ["stdout"]}),
    (["-hV"], {"start": ["stdout"]}),
    (["-n", "-h", "--foo"], {"start": ["stdout"]}),
    ["--foo", "-h"],
)

# --- variables, positional arguments, the program from a file ----------------

PROGRAM = {"p.jq": "# a comment\n.n + 1 # and another\n", **AB}

calls(
    "arguments",
    ["-n", "--arg", "x", "1", "$x"],
    ["-n", "$x", "--arg", "x", "1"],
    ["-nc", "--arg", "x", "1", "--arg", "y", "é \"q\"", "[$x, $y]"],
    # The first of two with one name stays.
    ["-nc", "--arg", "x", "1", "--arg", "x", "2", "[$x, $ARGS.named]"],
    ["-nc", "--arg", "x", "1", "--argjson", "x", "2", "[$x, $ARGS.named]"],
    ["-nc", "--argjson", "x", "2", "--arg", "x", "1", "[$x, $ARGS.named]"],
    ["-nc", "--argjson", "x", '{"b":1,"a":[1.0,1.10]}', "$x"],
    ["-n", "--argjson", "x", "100000000000000000000", "$x"],
    ["-n", "--argjson", "x", "nan", "$x"],
    ["-n", "--argjson", "x", "{a:1}", "$x"],
    ["-n", "--argjson", "x", "1 2", "$x"],
    ["-n", "--argjson", "x", "", "$x"],
    ["-n", "--arg", "x"],
    ["-n", ".", "--arg", "x"],
    ["-n", ".", "--argjson", "x"],
    ["-n", ".", "--slurpfile", "x"],
    ["-n", ".", "--rawfile", "x"],
    ["-n", "$x"],
    ["-nr", "--arg", "x", "--foo", "$x"],
    ["-nc", "--arg", "ARGS", "mine", "$ARGS"],
    ["-n", "--arg", "ENV", "mine", "$ENV.PAGER"],
    ["-nc", "--arg", "a-b", "1", "$ARGS.named"],
    ["-nc", "$ARGS"],
    ["-nc", "--arg", "x", "1", "$ARGS"],
    ["-nc", "--arg", "x", "1", "[$named, 1]"],
    ["-nc", "$__prog_args"],
    ["-nc", "--arg", "x", "1", "$__prog_args"],
    ["-nc", "--arg", "x", "1", "def f: $x; f, (2 as $x | $x), f"],
    (["-nc", "--slurpfile", "x", "a.json", "$x"], {"files": AB}),
    (["-nc", "--rawfile", "x", "a.json", "$x"], {"files": AB}),
    (["-nc", "--slurpfile", "x", "e.json", "$x"], {"files": {"e.json": ""}}),
    (["-nc", "--rawfile", "x", "e.json", "$x"], {"files": {"e.json": ""}}),
    (["-n", "--slurpfile", "x", "bad.json", "$x"], {"files": {"bad.json": "[1,\n"}}),
    ["-n", "--slurpfile", "x", "missing.json", "$x"],
    ["-n", "--rawfile", "x", "missing.json", "$x"],
    (["-nc", "--rawfile", "x", "bin", "$x"], {"files": {"bin": b"a\xffb\n"}}),
    # Positional.
    ["-nc", "$ARGS", "--args", "a", "b"],
    ["-nc", "--args", "$ARGS", "a", "b"],
    ["-nc", "--args", "$ARGS.positional", "a", "-r", "b", "--tab"],
    ["-nc", "--args", "$ARGS.positional", "a", "--", "-r", "b"],
    ["-nc", "$ARGS.positional", "--jsonargs", "1.0", "null", '{"a":1}', '"s"'],
    ["-nc", "$ARGS.positional", "--args", "a", "1", "--jsonargs", "2", "{}", "--args", "3"],
    ["-nc", "$ARGS.positional", "--args", "--jsonargs"],
    ["-nc", "$ARGS.positional", "--jsonargs", "1", "invalid"],
    ["-n", "--jsonargs", "null", "--", "invalid"],
    ["-n", "[$ARGS.positional[]|length]", "--jsonargs", "1 2"],
    # Between files: what comes before --args is a file, what comes after is not.
    (["-c", "[., $ARGS.positional]", "a.json", "--args", "b.json"], {"files": AB}),
    (["-c", "[., $ARGS.positional]", "a.json", "b.json", "--jsonargs", "7"], {"files": AB}),
    (["-c", "a.json", "--args", "[1]", "b.json"], {"files": AB}),
    # From a file: the first positional names the program, the rest are files.
    (["-f", "p.jq", "a.json"], {"files": PROGRAM}),
    (["-f", "p.jq", "a.json", "b.json"], {"files": PROGRAM}),
    (["a.json", "-f", "p.jq"], {"files": PROGRAM}),
    (["p.jq", "a.json", "-f"], {"files": PROGRAM}),
    (["--from-file", "p.jq", "b.json"], {"files": PROGRAM}),
    (["-cf", "p.jq", "b.json"], {"files": PROGRAM}),
    (["-fc", "p.jq", "b.json"], {"files": PROGRAM}),
    (["-f", "p.jq"], {"files": PROGRAM, "stdin": '{"n":10}'}),
    (["-n", "-f", "p.jq", "--arg", "x", "1", "--args", "q"], {"files": {"p.jq": "$x, $ARGS.positional[]"}}),
    ["-n", "-f", "missing.jq"],
    ["-n", "-f"],
    (["-n", "-f", "dir"], {"files": {"dir": None}, "unix": True}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": ""}}),
    (["-f", "p.jq"], {"files": {"p.jq": ""}, "stdin": "1"}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": "# nothing\n"}}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": "def f: 1;\n"}}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": "def f: 1;\r\nf\r\n+ 2\r\n"}}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": "#!/usr/bin/jq -nf\n1\n"}}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": b".\0invalid"}}),
    (["-n", "-f", "p.jq"], {"files": {"p.jq": b"\xef\xbb\xbf1\n"}}),
)

# --- input -------------------------------------------------------------------

BROKEN = "1\n2\n{\"a\": x}\n3\n"

calls(
    "input",
    (["-c", ".", "a.json"], {"files": AB}),
    (["-c", ".", "a.json", "b.json"], {"files": AB}),
    on('1 "a"[2]{"b":3}null true', "-c", "."),
    on("1 2 3", "."),
    on("[1][2]", "-c", "."),
    on("truefalse", "."),
    on("1,2", "."),
    on("\n\n1\n\n\n2\n\n", "."),
    on('\r\n{"a":1}\r\n\t2\r\n', "-c", "."),
    on("", "."),
    on("", "1"),
    on(" \n\t\n", "."),
    on("", "-s", "-c", "."),
    on(" \n", "-s", "-c", "."),
    on("", "-n", "1"),
    on("", "-R", "."),
    on("", "-Rs", "."),
    (["."], {"files": {"e.json": ""}, "stdin": "1"}),
    ([".", "e.json"], {"files": {"e.json": ""}, "stdin": "1"}),
    # A line that has no end.
    on("1\n2", "."),
    on("12", "."),
    on('"a"', "."),
    on("a\nb", "-R", "."),
    # A number goes on in the next file: there is no end between two files.
    ([".", "x", "y"], {"files": {"x": "1", "y": "2"}}),
    (["-c", ".", "x", "y"], {"files": {"x": "[1,", "y": "2]"}}),
    (["-R", ".", "x", "y"], {"files": {"x": "a", "y": "b\n"}}),
    # Broken.
    on(BROKEN, "-c", "."),
    on(BROKEN, "-c", "-s", "."),
    on(BROKEN, "-n", "[inputs]"),
    on(BROKEN, "-nc", "inputs"),
    on(BROKEN, "-nc", "[.,input,input]"),
    on(BROKEN, "-nc", "try input catch ., try input catch ., try input catch ., try input catch ."),
    on("1 2 ]", "."),
    on("{", "."),
    on("[1,2", "."),
    on("[1,\n\n2", "."),
    on("[1,]", "."),
    on("[1 2]", "."),
    on('{"a" 1}', "."),
    on('{"a":1,}', "."),
    on("{a:1}", "."),
    on("{'a':1}", "."),
    on("{1:2}", "."),
    on("'a'", "."),
    on("foobar", "."),
    on("nul", "."),
    on("tru\n", "."),
    on("}", "."),
    on("]", "."),
    on(":", "."),
    on("[}", "."),
    on("{]", "."),
    on('"a', "."),
    on('"a\n', "."),
    on('"a\nb"', "."),
    on('"a\tb"', "."),
    on('"\\x"', "."),
    on('"\\u12"', "."),
    on('"\\u12G4"', "."),
    on('"\\ud83d"', "."),
    on('"\\ud83d\\ude00 \\udc00 \\ud800x"', "."),
    on("01", "."),
    on("1.", "."),
    on(".5", "."),
    on("+1", "."),
    on("-", "."),
    on("1e", "."),
    on("1e+", "."),
    on("--1", "."),
    on("0x10", "."),
    on("1a", "."),
    on("// c\n1", "."),
    on("# c\n1", "."),
    on("nan", "."),
    on("NaN", "."),
    on("[nan, -nan]", "-c", "."),
    on("Infinity", "."),
    on("-Infinity", "."),
    on("infinity", "."),
    on("{}\0{}", "-c", "."),
    # A key that repeats: the last value, at the place of the first.
    on('{"a":1,"b":2,"a":3}', "-c", "."),
    # In a file the message names no file; a run-time error does.
    (["-c", ".", "bad.json", "a.json"], {"files": {**AB, "bad.json": BROKEN}}),
    (["-c", ".", "a.json", "bad.json"], {"files": {**AB, "bad.json": "{"}}),
    # Byte order mark, invalid UTF-8.
    on(b"\xef\xbb\xbf[1]\n", "-c", "."),
    on(b"\xef\xbb\xbf[1]\n", "-R", "."),
    on(b"\xef\xbb[1]\n", "-c", "."),
    on(b"1\n\xef\xbb\xbf2\n", "-c", "."),
    ([".", "x", "y"], {"files": {"x": b"\xef\xbb\xbf1\n", "y": b"\xef\xbb\xbf2\n"}}),
    on(b"\xff\xfe[\x001\x00]\x00", "-c", "."),
    on(b'"a\xffb\xc3"\n', "."),
    on(b'"\xe2\x82"\n', "."),
    on(b'"\xed\xa0\x80\xf0\x9f\x98"', "."),
    on(b'{"\xff":1}', "-c", "keys[0], ."),
    on(b"a\xffb\n\xc3\n", "-R", "."),
    on(b"a\xffb\n\xc3\n", "-Rs", "."),
    on(b"\xff", "."),
    # Without a program.
    on("[1]"),
    on("[1]", "-c"),
    ([], {"stdin": ""}),
    ["-n"],
    (["-c", "a.json"], {"files": AB}),
    # input, inputs.
    on(THREE, "-n", "input"),
    on(THREE, "-nc", "[inputs]"),
    on(THREE, "-nc", "[., input]"),
    on(THREE, "-nc", "[limit(2; inputs)], input"),
    on(THREE, "-c", "[., input]"),
    on(THREE, "-c", "[., inputs]"),
    on("1\n2\n", "-c", "[., input]"),
    on("1", "-c", "[., try input catch .]"),
    on("", "-n", "input"),
    on("", "-n", "try input catch ."),
    on("", "-nc", "[inputs]"),
    on(THREE, "-n", "reduce inputs as $x (0; . + $x)"),
    on(THREE, "-n", "first(inputs)"),
    on(THREE, "-c", "-s", "[., try input catch .]"),
    on(THREE, "-nc", "-s", "[., input]"),
    on(THREE, "-nc", "-s", "[., inputs]"),
    (["-nc", "[inputs]", "a.json", "b.json"], {"files": AB}),
    (["-nc", "[inputs]", "a.json", "missing.json", "b.json"], {"files": AB}),
    # Slurp.
    (["-sc", ".", "a.json", "b.json"], {"files": AB}),
    (["-sc", "length", "a.json", "a.json"], {"files": AB}),
    (["-sc", ".", "e.json", "b.json"], {"files": {**AB, "e.json": ""}}),
    # The same with a YAML file in the middle is in `beyond.rs`.
    (["-sc", ".", "a.json", "two.json", "b.json"], {"files": {**AB, "two.json": TWO}}),
    (["-sc", "map(.n), input_filename", "a.json", "two.json", "b.json"], {"files": {**AB, "two.json": TWO}}),
    # Raw.
    on("a\n\nb\r\n", "-R", "."),
    on('1\n"2"\n', "-R", "tonumber? // ."),
    on("a\nb\nc\n", "-nR", "."),
    on("a\nb\nc\n", "-nR", "[inputs]", "-c"),
    on("a\nb\nc\n", "-nR", "input"),
    on("a\nb\nc", "-nRs", "."),
    on("a\nb\nc", "-nRs", "input"),
    on("a\nb\nc", "-nRsc", "[inputs]"),
    on("a\nb\nc", "-Rc", "[., input]"),
    on("a\0b\nc\0d\ne", "-Rc", "."),
    on("a\0b\nc\0d\ne", "-Rs", "."),
    (["-R", ".", "x", "y"], {"files": {"x": "1\n2\n", "y": "3\n"}}),
    (["-Rs", ".", "x", "y"], {"files": {"x": "1\n2\n", "y": "3\n"}}),
    # Files that cannot be read.
    ([".", "missing.json"], {"files": AB}),
    (["-c", ".", "a.json", "missing.json"], {"files": AB}),
    (["-c", ".", "missing.json", "a.json"], {"files": AB}),
    (["-c", ".", "a.json", "missing.json", "b.json"], {"files": AB}),
    (["-c", ".", "missing.json", "gone.json", "a.json", "b.json"], {"files": AB}),
    (["-c", "-s", ".", "a.json", "missing.json", "b.json"], {"files": AB}),
    (["-c", "-n", "1", "missing.json"], {"files": AB}),
    (["-c", "-n", "input", "missing.json", "b.json"], {"files": AB}),
    (["-c", ".", "dir"], {"files": {"dir": None}, "unix": True}),
    (["-c", ".", "a.json", "dir", "b.json"], {"files": {**AB, "dir": None}, "unix": True}),
    (["-c", "-s", ".", "a.json", "dir", "b.json"], {"files": {**AB, "dir": None}, "unix": True}),
    # Streams.
    on('{"a":[1,{"b":2}],"c":[]}', "-c", "--stream", "."),
    on("1 [] {}", "-c", "--stream", "."),
    on("[1][2]", "-c", "-s", "--stream", "."),
    on("[1,[2]]", "-nc", "--stream", "fromstream(inputs)"),
    on("[1,[2]]", "-nc", "--stream", "fromstream(1|truncate_stream(inputs))"),
    on('{"a":[1,2', "-c", "--stream", "."),
    on('{"a":[1,2', "-c", "--stream-errors", "."),
    on("[", "-c", "--stream-errors", "."),
    on('{"a":1,"b",', "--stream", "-c", "."),
    on('{{"a":"b"}}', "--stream", "-c", "."),
    on("[1,2", "-c", "--stream", "--seq", "."),
    (["-c", "--stream", ".", "a.json", "two.json", "b.json"], {"files": {**AB, "two.json": TWO}}),
    (["-c", "--stream", "-s", ".", "a.json", "two.json", "b.json"], {"files": {**AB, "two.json": TWO}}),
    (["-c", "--stream", "-n", "fromstream(inputs)", "a.json", "two.json", "b.json"], {"files": {**AB, "two.json": TWO}}),
    (["-c", "--stream", "select(length == 2) | .[1], input_filename", "a.json", "two.json", "b.json"], {"files": {**AB, "two.json": TWO}}),
    # Sequences.
    on("\x1e1\n\x1e[2]\n", "-c", "--seq", "."),
    on("\x1e1\n\x1e[2]\n", "-c", "."),
    on("1\x1e2 3\n[0,1\x1e[4,5]true\"ab\"{\"c\":4\x1e{}{\"d\":5,\"e\":6\"\x1efalse\n", "-ce", "--seq", "."),
    on('"foo', "-c", "--seq", "."),
    on('"foo', "-ce", "--seq", "."),
    on("1", "-c", "--seq", "."),
    on("1\n", "-cen", "--seq", "[inputs] == []"),
    # Deep.
    on("[" * 300 + "]" * 300, "-c", "."),
    on("[" * 10001 + "]" * 10001, "-c", "."),
)

# --- output ------------------------------------------------------------------

EVERY = '[null,false,true,0,"s",[],{},[1,[2]],{"a":{"b":[1]},"c":"d"}]'

calls(
    "output",
    # Numbers as they were read, and as they come out of arithmetic.
    *[
        on(number, "-c", program)
        for number in [
            "1.0", "1.10", "100000000000000000000", "1e1000", "-1e1000", "-0", "0", "-0.0", "0.0", "1e17", "1E17",
            "1e-5", "1.5e300", "1e3", "1E+2", "0.1", "0.00001", "0.000001", "0.0000001", "123456789012345678",
            "9007199254740993", "-9007199254740993", "18446744073709551616", "3.141592653589793238462643383279",
            "1e-400", "5e-324", "1.7976931348623157e308", "1.7976931348623159e308", "0e10", "100e-2",
        ]
        for program in [".", "[.]", ". + 0", "-."]
    ],
    ["-nc", "1.0, 1.10, 100000000000000000000, 1e1000, -0, [-0], 1e17, 1e-5"],
    ["-nc", "10/2, 1/3, 2/3, 10/4, 0.1+0.2, 3.0*2, 1e17+0, 1e16+1, 1e18*10"],
    ["-nc", "nan, infinite, -infinite, [nan, infinite, -infinite]"],
    ["-nc", "[nan]|tojson, tostring"],
    ["-nc", "[1.0, 1.10, 100000000000000000000, 1e1000, -0]|tojson, map(tostring)"],
    ["-nr", '"\\(1.0) \\(1.10) \\(10/2) \\(1e17) \\(100000000000000000000) \\(nan)"'],
    on("[1.0, 1.10, 100000000000000000000, 1e1000]", "-c", "tojson, tostring, map(tostring), map(. == 1)"),
    on("[1.0, 1.10, 100000000000000000000]", "-c", "sort, unique, min, max, add"),
    on("[100000000000000000000, 100000000000000000001]", "-c", ".[0] == .[1], unique"),
    on('["1.0", "1.10", "100000000000000000000", "1e1000", "0x1", " 1", "nan"]', "-c", ".[] | try tonumber catch ."),
    ["-nc", "1e1000 | floor, sqrt, -., . - ."],
    ["-nc", "[range(0; 1; 0.3)], [range(5)], (5|floor), (5.5|floor, ceil, round, trunc)"],
    ["-nc", "1000000, 10000000, 1e15, 1e16, 1e17, 1e18, 1e19 | ., . + 0"],
    ["-nc", "0.001, 0.0001, 0.00001, 0.000001 | ., . + 0"],
    ["-nc", "5 % 3, -5 % 3, 5 % -3, 5.9 % 3.9, 1e19 % 7, (nan % 5), (5 % infinite)"],
    ["-nc", "now | type"],
    ["-nc", "1, 1.5, -3 | @text, @json"],
    ["-nc", "4294967296 * 4294967296, 9007199254740992 + 1, 3 * 1.1"],
    ["-nc", "[1,2,3] | .[1.7], .[-1], .[1e1000], .[nan]"],
    # The order of keys.
    on('{"b":1,"a":2,"C":3,"é":4,"B":5}', "-c", ".", "-S"),
    on('{"b":1,"a":2,"C":3,"é":4,"B":5}', "-c", "."),
    on('{"b":1,"a":2,"C":3}', "-c", "keys, keys_unsorted, to_entries, [.[]], [paths]"),
    on('{"b":1,"a":2,"c":3}', "-c", 'del(.a), del(.b), del(.b, .c), (del(.b) | .b = 9), delpaths([["b"],["c"]])'),
    on('{"b":1,"a":2}', "-c", '. + {"c":3,"b":4}, {"c":3,"b":4} + ., . * {"a":{"z":1}}, .a = 0, .d = 0'),
    on('{"b":1,"a":2}', "-c", "with_entries(.value += 1), with_entries(select(.key == \"b\")), map_values(. + 1)"),
    on('{"b":1,"a":2}', "-c", "to_entries | reverse | from_entries"),
    on('{"b":{"z":1,"y":2},"a":[{"d":1,"c":2}]}', "-S", "."),
    on('{"b":{"z":1,"y":2},"a":[{"d":1,"c":2}]}', "-Sc", "tojson, tostring, keys_unsorted, .b"),
    on('{"b":{"z":1,"y":2},"a":[{"d":1,"c":2}]}', "-c", "tojson, [..|numbers], [paths(scalars)]"),
    on('[{"k":"b","v":1},{"k":"a","v":2},{"k":"b","v":3}]', "-c", "group_by(.k), sort_by(.k), unique_by(.k)"),
    on('[{"k":"b","v":1},{"k":"a","v":2}]', "-c", "map({(.k): .v}) | add"),
    ["-nc", '{b:1, a:2, "c d":3, "x":{y:1}}, {(("b","a")):1}'],
    ["-nc", '{"a":1,"b":2} | {b, a, c:3}'],
    ["-nc", "[{},{b:1},{a:1},{a:1,b:0},null,true,false,\"a\",\"A\",[1],[],0,-1] | sort"],
    # Strings.
    on('"\\u0000\\u0001\\u001f\\b\\f\\n\\r\\t\\"\\\\\\/\\u007f\\u0080\\u009f\\u2028\\u2029\\ufeff\\uffff"', "."),
    on('"\\u0000\\u0001\\u001f\\b\\f\\n\\r\\t\\"\\\\\\/\\u007f\\u0080\\u009f\\u2028\\u2029\\ufeff\\uffff"', "-a", "."),
    on('"\\u0001\\b\\t\\"\\\\\\u007f\\u0080"', "-r", "."),
    on('"\\u0001\\b\\t\\"\\\\\\u007f\\u0080"', "-ra", "."),
    on('"é 😀 日本 <&>\'"', "."),
    on('"é 😀 日本 <&>\'"', "-a", "."),
    on('"é 😀 日本 <&>\'"', "-r", "."),
    on('"é 😀 日本 <&>\'"', "-ra", "."),
    on('{"é😀\\n":1}', "-ac", "., keys"),
    on('{"é😀\\n":1}', "-a", "."),
    on('"é😀"', "-a", "tojson, length, utf8bytelength, @json"),
    on('"a\\u0000b"', "-r", "."),
    # Without line breaks, with NUL.
    ["-nj", '"a", 1, [2], "b\\n", null'],
    ["-njc", '[1], {"a":1}'],
    ["-nja", '"é"'],
    ["-n", "--raw-output0", '"a", 1, [2], "b\\n"'],
    ["-n", "--raw-output0", '"a", "b\\u0000c", "d"'],
    ["-n", "--raw-output0", "-j", '"a", "b"'],
    ["-n", "--raw-output0", "-r", '"a", "b"'],
    ["-n", "--raw-output0", "-a", '"é", "b\\u0000c"'],
    ["-n", "--seq", "1, [2], \"a\""],
    ["-nr", "--seq", "1, \"a\""],
    ["-nj", "--seq", "1, \"a\", [1]"],
    # The layout.
    on(EVERY, "."),
    on(EVERY, "-c", "."),
    on(EVERY, "--tab", "."),
    on(EVERY, "--indent", "0", "."),
    on(EVERY, "--indent", "1", "."),
    on(EVERY, "--indent", "7", "."),
    ["-n", "[], {}, [[]], [{}], {a:[]}, {a:{}}"],
    # Colours, asked for.
    on(EVERY, "-C", "."),
    on(EVERY, "-Cc", "."),
    on(EVERY, "-C", "--tab", "."),
    on(EVERY, "-CS", "--indent", "1", "."),
    on(EVERY, "--color-output", ".[]"),
    on(EVERY, "-Cr", ".[4], .[8]"),
    on(EVERY, "-CM", "-c", "."),
    on(EVERY, "-MC", "-c", "."),
    ["-nCj", '"a", 1, null'],
    ["-nCa", '"é", {"é":1}'],
    ["-nCc", '{"b":1,"a":{}}, [[]], [{}]'],
    ["-nC", "--seq", "1"],
    ["-nCc", "1.10, 1e1000, nan, -0"],
    (["-nCc", "1"], {"env": {"NO_COLOR": "1"}}),
    (["-nc", "1"], {"env": {"NO_COLOR": ""}}),
    (["-nc", "[1]"], {"env": {"JQ_COLORS": "4;31"}}),
    *[
        on(EVERY, "-Cc", ".", env={"JQ_COLORS": colors})
        for colors in [
            "4;31", ":", "::::::::", "0;30:0;31:0;32:0;33:0;34:1;35:1;36:1;37", "0;37:0;31:0;35:0;34:0;36", "",
            "38;2;255;173;173:38;2;255;214;165", "1:2:3:4:5:6:7:8:9:10", "/", "[30", "30m", "30:31m:32", "30:*:31",
            "invalid", "1;31:invalid",
        ]
    ],
    (["-n", "1"], {"env": {"JQ_COLORS": "invalid"}}),
    on(EVERY, "-C", ".", env={"JQ_COLORS": "0;30:0;31:0;32:0;33:0;34:1;35:1;36:1;37"}),
)

# --- exit codes --------------------------------------------------------------

ERRORS = '{"a":1}\n{"a":"x"}\n{"a":3}\n'

calls(
    "exit codes",
    ["-n", "1"],
    ["-n", "null"],
    ["-n", "empty"],
    *[["-ne", program] for program in ["1", "null", "false", "true", "0", '""', "[]", "empty", "1, null", "null, 1", "false, empty"]],
    ["-ne", "error"],
    ["-ne", "1, error(\"x\")"],
    ["-ne", "null, error(\"x\")"],
    ["-ne", "}"],
    ["-ne", "halt"],
    ["-ne", "null, halt"],
    ["-ne", "false | halt_error"],
    on("1\nnull\n", "-e", "."),
    on("null\n1\n", "-e", "."),
    on("1\n2\n", "-e", "select(. == 1)"),
    on("1\nnull\n", "-e", "select(. == 2)"),
    on("1\nnull\n", "-e", "select(. == null)"),
    on("null\n1\n", "-e", "select(. == null)"),
    on("", "-e", "."),
    on("", "-e", "-s", "."),
    on(BROKEN, "-e", "."),
    on("null x", "-e", "."),
    (["-e", ".", "missing.json"], {}),
    (["-e", ".n", "b.json", "missing.json"], {"files": AB}),
    # At run time: the message has the place, the next input goes on.
    on(ERRORS, ".a + 1"),
    on(ERRORS, "-e", ".a + 1"),
    on('{"a":1}\n{"a":"x"}\n', ".a + 1"),
    on('{"a":1}\n{"a":"x"}\n', "-e", ".a + 1"),
    on(ERRORS, "-c", ".a, (.a + 1), .a"),
    on(ERRORS, "-s", ".[1].a + 1"),
    on(ERRORS, "-n", "[inputs.a] | add"),
    on(ERRORS, "-n", "inputs | .a + 1"),
    (["-c", ".n.x", "a.json", "b.json"], {"files": AB}),
    (["-c", "-s", ".[0].n.x", "a.json", "b.json"], {"files": AB}),
    on("1 2 3", ".a"),
    on("1\n\n\n2", ".a"),
    on('{"a":\n1}\n', ".a.b"),
    on('{"a":\n1}', ".a.b"),
    on("a\nb\n", "-R", ".a"),
    *[
        ["-n", program]
        for program in [
            'error("x")', "error", "error(null)", 'error({"a":1})', "error([1,2])", "error(1.10)", 'error("a\\nb")', 'error("")',
            '"x" | error', '{"a":1} | error', '1 | .[0]', '1 | .a', '1 | .[]', 'null | .[] ', '"a" | .b', '[1] | .a', '{} | .[0]',
            '{} - 1', '{} + 1', '[] - {}', '1 / 0', '1 % 0', '"a" * {}', '[] | implode', '"a" | tonumber', '{} | tonumber',
            '[1] | join(",") | .a', '{a:1} | keys | .a', '[1,"a"] | add', '1 | keys', '1 | length', 'true | length', '"a" | test(1)',
            '"a" | test("(")', '[1,2] | .["a"]', '{"a":[1,2,3]} | .a["b"]', '1 as [$a] | $a', '1 | ltrimstr(1)', '"a" | ascii_downcase | .[0]',
            '[] | first', '[limit(-1; 1, 2)]', '"x" | fromjson', '"[1," | fromjson', '"" | fromjson', '"abc" | @base64d', '"a" | splits(1)',
            '{} | sort', '{"a":1} | has(0)', '[1] | has("a")', '1 | tojson | fromjson | .a', 'break', 'label $f | break $f, 1', '[1] | .[0] = (1 | .a)',
            '"\\(1;2)"', '{a:1} | .a.b.c = 1', 'try error("x") catch error("y: " + .)', '"' + "long " * 20 + '" | .a',
            '[range(100)] | .a', '{"a":"' + "x" * 60 + '"} | . + 1', '[range(30)] - 1', '"é" * 30 | . - 1', '{} | @csv', '[{}] | @tsv',
            '"2015" | strptime("%Y-%m") ', '"a" | todate', 'splits("a")', '{} | ltrimstr("a") | explode', 'getpath(["a","b"]) = 1 | getpath(["a",0])',
            '{"a":1} | getpath(["a","b"])', '[1] | del(.a)', '[1] | del(.[0].a)', '1 | del(.a)', 'paths(1) = 1', '(1,2) = 3', 'input_line_number | .a',
        ]
    ],
    # Compilation: only the first words of the message count.
    *[
        ["-n", program]
        for program in [
            "}", "{", "[", "(1", "1 +", ".a.", ".[", "foo", "foo(1)", "$x", "if 1 then 2", "1 as x | 2", "def f: 1", "def f: 1;", '"a', "'a'", "{a b}", "try", "|", ". |", "%", "map", "map(1;2)",
            "$__loc", "@foo \"x\"", "reduce . as $x", "break $x", "import \"a\" as a", "1 2", "..a", ".a.[", "?", "{(1)}", "{\"a\":1 | 2}", "1 // ", "@", "import \"missing\" as m; 1", "include \"missing\"; 1",
        ]
    ],
    ["-n", ""],
    ["-n", " "],
    ["-n", "# only"],
    on("1", ""),
    # halt, halt_error.
    ["-n", "halt"],
    ["-n", "1, halt, 2"],
    on(THREE, "., halt"),
    on(THREE, "if . == 2 then halt else . end"),
    ["-n", '"bye" | halt_error'],
    ["-n", '"bye\\n" | halt_error'],
    ["-n", '"bye\\n" | halt_error(1)'],
    ["-n", '"" | halt_error'],
    ["-n", '"a\\u0000b" | halt_error'],
    ["-n", '"é" | halt_error', "-a"],
    ["-n", "halt_error"],
    ["-n", "halt_error(0)"],
    ["-n", "halt_error(3)"],
    ["-n", "halt_error(256)"],
    ["-n", "halt_error(-1)"],
    ["-n", "halt_error(1.9)"],
    ["-n", 'halt_error("a")'],
    ["-n", '{"b":1,"a":[1,2]} | halt_error'],
    ["-n", '{"b":1,"a":[1,2]} | halt_error(2)', "-S"],
    ["-n", '{"b":1,"a":[1,2]} | halt_error', "-C"],
    ["-n", "1.10 | halt_error"],
    ["-n", "true | halt_error(0)"],
    ["-n", '1, ("x" | halt_error(4)), 2'],
    ["-ne", '1, ("x" | halt_error(0))'],
    ["-n", 'try ("x" | halt_error) catch "caught"'],
    ["-n", '("x" | halt_error)?, 2'],
    ["-n", '1, ("x" | halt_error) // 3'],
    on(THREE, 'if . == 2 then "stop\\n" | halt_error else . end'),
    # A negative code is no failure, but one with -e.
    ["-n", '"x" | halt_error(-1)'],
    ["-n", '"x" | halt_error(-3)'],
    ["-n", '1, ("x" | halt_error(-1)), 2'],
    ["-n", '"x" | halt_error(-256)'],
    ["-n", '"x" | halt_error(-257)'],
    ["-n", '"x" | halt_error(-1.9)'],
    ["-ne", "halt_error(-1)"],
    ["-ne", '"x" | halt_error(-1)'],
    ["-ne", '"x" | halt_error(-3)'],
    ["-ne", '1, ("x" | halt_error(-1)), 2'],
    ["-ne", '"x" | halt_error(-256)'],
    ["-ne", '"x" | halt_error(-257)'],
    ["-ne", '"x" | halt_error'],
    ["-ne", '{"a":[1]} | halt_error'],
    ["-ne", '"x" | halt_error(3)'],
    ["-ne", '"x" | halt_error(256)'],
    ["-ne", 'null, ("x" | halt_error(0))'],
    ["-ne", 'null | halt_error'],
    on(THREE, "-e", 'if . == 2 then "stop\\n" | halt_error(-1) else null end'),
)

# --- functions the engine lacks, or that need the command line ----------------

NESTED = {
    "m/a.jq": 'module {"v":1};\ndef a: "a"; def b($x): $x + 1;\n',
    "m/deep/deep.jq": 'import "a" as a;\ndef d: "deep " + a::a;\n',
    "m/data.json": '{"k":1}\n{"k":2}\n',
    "m/bad.jq": "def x: ;\n",
    "n/a.jq": 'def a: "other a";\n',
}

calls(
    "functions",
    on('["a","b c",1,1.10,null,true,"x\\ty\\n\\r\\\\z"]', "-r", "@tsv"),
    on('["a","b\\"c",1,1.10,null,false,"x,y\\nz"]', "-r", "@csv"),
    on('["a",1]', "@tsv, @csv"),
    on("[]", "-r", "@tsv, @csv"),
    on('[["a"],["b"]]', "-r", ".[] | @tsv, @csv"),
    on("[[1]]", "@tsv"),
    on("[{}]", "@csv"),
    on('"a"', "@tsv"),
    on('{"a":1}', "@csv"),
    on('["a","\\u0000\\u007f é"]', "@tsv, @csv"),
    on('[100000000000000000000,1e1000,0.1,-0]', "-r", "@tsv, @csv"),
    on('["<&\'\\">", 1, "é /?"]', "-r", "@html, @json, @text, @sh"),
    on('"<&\'\\"> é/?=+%"', "-r", "@html, @uri, @sh, @base64, @json, (@uri|@urid), (@base64|@base64d)"),
    on('["a b","c"]', "-r", '@sh "echo \\(.)", @tsv "x\\(.)", @csv "\\(.)", @html "<\\(.[0])>", @uri "?q=\\(.[0])"'),
    ["-nc", "2 | IN(1, 2, 3), IN(5)"],
    ["-nc", "IN(1, 2; 2, 3), IN(1; 2)"],
    ["-nc", "[1,2,3] | map(select(IN(2, 3)))"],
    on('[{"id":1,"v":"a"},{"id":2,"v":"b"},{"id":1,"v":"c"}]', "-c", "INDEX(.id), INDEX(.[]; .v)"),
    on('[{"id":1,"v":"a"},{"id":2,"v":"b"}]', "-c", "[JOIN(INDEX(.id); .[]; .id|tostring; add)], JOIN(INDEX(.id); .id|tostring)"),
    ["-nc", "[1,1,2] | group_by(.), unique_by(.), ([65] | implode)"],
    # Where the input comes from.
    (["-c", "[input_filename, input_line_number, .n]", "a.json", "b.json"], {"files": AB}),
    on("1\n2\n\n3", "-c", "[input_filename, input_line_number]"),
    on("1 2\n3", "-c", "[., input_line_number]"),
    (["-nc", "input_filename, (inputs | [input_filename, .n]), input_filename", "a.json", "b.json"], {"files": AB}),
    (["-nc", "input_line_number", "a.json"], {"files": AB}),
    (["-sc", "[input_filename, input_line_number]", "a.json", "b.json"], {"files": AB}),
    (["-Rc", "[input_filename, input_line_number, .]", "x", "y"], {"files": {"x": "1\n2", "y": "3\n"}}),
    (["-c", "input_filename", "d/a.json", "./b.json"], {"files": {"d/a.json": "1", "b.json": "2"}}),
    # The environment.
    (["-n", "$ENV.VAR, env.VAR, $ENV.MISSING"], {"env": {"VAR": "a é"}}),
    (["-nc", "($ENV|type), (env|type), $ENV == env, ($ENV|has(\"VAR\"))"], {"env": {"VAR": ""}}),
    (["-n", "def f: $ENV.VAR; f"], {"env": {"VAR": "1"}}),
    ["-nc", "$__loc__"],
    ["-nc", "\n\n$__loc__, (1\n|$__loc__)"],
    ["-nc", "try error(\"\\($__loc__)\") catch ."],
    # debug, stderr.
    ["-n", "1 | debug"],
    ["-nc", '{"b":1,"a":"é"} | debug, stderr'],
    ["-n", '[1,2] | debug("m"), debug("\\(length) items"), debug(.[]), debug(empty)'],
    ["-n", '"x" | debug, debug("m")'],
    ["-n", "[1.10] | debug", "-C"],
    ["-nc", '{"b":1,"a":2} | debug, stderr', "-S"],
    ["-n", '"é" | debug, stderr', "-a"],
    ["-nr", '"a\\nb" | stderr, debug'],
    ["-ncj", '"hello\\nworld", null, [false, 0], {"foo":["bar"]}, "\\n" | stderr'],
    ["-n", "[1] | stderr | empty"],
    on(THREE, "debug | select(. == 2)"),
    ["-n", '1 | debug | error("x")'],
    # What there is.
    ["-n", "builtins | length > 0, type"],
    ["-nc", '[builtins | contains(["IN/1"], ["input_filename/0"], ["halt_error/1"], ["map/1"])]'],
    ["-nc", "[builtins[] | select(startswith(\"_\"))]"],
    ["-n", "$JQ_BUILD_CONFIGURATION | type"],
    ["-nc", "get_search_list | length"],
    ["-n", "have_decnum, have_literal_numbers"],
    ["-n", "splits"],
    ["-nc", "[splits(\"a\")]?, ([1,[2]] | getpath([1,0]), flatten, tojson), ({} | .a.b |= 1), ([3,1,2] | sort, min, max)"],
    ["-nc", '"test" | ltrimstr("te"), rtrimstr("st"), trimstr("t"), ascii_upcase, explode, ([.[1:3], .[-2:]]), indices("t"), (split("") | join("-"))'],
    ["-nc", '"a1b22" | [scan("[0-9]+")], sub("(?<d>[0-9]+)"; "<\\(.d)>"), gsub("[0-9]"; ""), [match("[a-z]"; "g").offset], capture("(?<l>[a-z])(?<d>[0-9])"), test("B"; "i")'],
    ["-nc", '1425599621 | todate, gmtime, (gmtime|mktime), strftime("%A, %B %d, %Y"), ("2015-03-05T23:51:47Z" | fromdate, strptime("%Y-%m-%dT%H:%M:%SZ"))'],
    ["-nc", "[1,2,3] | limit(2; .[]), first, last, nth(1), until(length < 2; .[1:]), any, all, (tostream), (. as [$a, $b] | $a + $b)"],
    ["-nc", "[1,2] | getpath([5]), pick(.[1]), have_literal_numbers, (tojson|fromjson), (-1|abs), (splits(\"a\")?), add(.[]), have_decnum"],
    ["-nc", "reduce range(5) as $i (0; . + $i), foreach range(3) as $i (0; . + $i; [$i, .]), [recurse(if . < 3 then . + 1 else empty end)], [range(3)] | tojson"],
    ["-nc", "@text \"x\\($x)\"", "--arg", "x", "1"],
    ["-nc", '[1,2,3] | .[1:] = ["x"], (.[0] |= empty), (to_entries), IN([1,2,3]), (.[] += 1), walk(if type == "number" then . + 1 else . end)'],
    ["-nc", "{} | .a += 1, .a //= 2, (.a.b.c = 1), (.a[2] = 1), limit(0; 1), getpath([\"a\",\"b\"])"],
    ["-nc", "significand?, (8 | significand, logb, frexp, exp2, exp10, log2, log10, cbrt), ([1,2] | combinations?), ([[1,2],[3]] | [combinations]), pow(2;10), ldexp(1;2)"],
    ["-nc", '"abc" | ascii_downcase, tojson, utf8bytelength, ("YWJj"|@base64d), trim, ltrim, rtrim, ([.,.]|join(",")), (.*2), (.*0), (./"b")'],
    ["-nc", "getpath([\"a\"]), ({a:[1,{b:2}]} | [paths], [paths(type == \"number\")], del(.a[0]), to_entries, tostream)"],
    ["-nc", "[limit(3; repeat(1))], [while(false; 1)], ([1,2,3,4] | bsearch(3), bsearch(9)), splits(\"x\")?, ([[1,2],[3,4]] | transpose, inside([[1,2],[3,4],[5]])), ({} | isempty(empty)), error(null)?"],
    ["-nc", "(1,null,\"a\",[],{},true) | type, scalars, (arrays|1), (values|2), tojson, not"],
    ["-n", 'ltrimstr("a"), getpath([]), input_line_number'],
    ["-nc", '@json "x\\([1,"a"])", "\\("in \\("er")")"'],
    # Modules.
    (["-nc", "-L", "m", 'import "a" as a; [a::a, a::b(1)]'], {"files": NESTED}),
    (["-nc", "-Lm", 'import "a" as a; a::a'], {"files": NESTED}),
    (["-nc", "--library-path", "m", 'include "a"; a, b(2)'], {"files": NESTED}),
    (["-nc", 'include "a"; a', "-L", "m", "-L", "n"], {"files": NESTED}),
    (["-nc", "-L", "n", "-L", "m", 'include "a"; a'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "deep" as d; d::d'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "data" as $d; $d, $d::d'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "a" as a; "a" | modulemeta'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "a" as a {"search":"./"}; a::a'], {"files": NESTED}),
    (["-nc", 'import "a" as a {"search":"./m"}; a::a'], {"files": NESTED}),
    (["-nc", 'import "a" as a {"search":"m"}; a::a'], {"files": NESTED}),
    (["-nc", 'import "m/a" as a {search:"./"}; a::a'], {"files": NESTED}),
    (["-nc", 'import "m/a" as a; a::a'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "bad" as b; 1'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "missing" as b; 1'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "a" as a; a::c'], {"files": NESTED}),
    (["-nc", "-L", "m", 'import "a" as a; a'], {"files": NESTED}),
    (["-nc", "-L", "none", "1"], {}),
    (["-nc", "-f", "p.jq"], {"files": {**NESTED, "p.jq": 'include "a" {search:"./m"}; a\n'}}),
    (["-nc", "-L", "m", "-f", "p.jq"], {"files": {**NESTED, "p.jq": 'import "a" as x; x::a\n'}}),
    (["-nc", "-f", "q/p.jq"], {"files": {"q/p.jq": 'include "l" {search:"./"}; l\n', "q/l.jq": "def l: 7;\n"}}),
    # ~/.jq as a file is read before the program, as a directory it is searched.
    (["-n", "home"], {"files": {".jq": 'def home: "from ~/.jq";\n'}}),
    (["-n", 'include "g"; g'], {"files": {".jq/g.jq": "def g: 1;\n"}}),
    (["-n", "-L", "m", "home"], {"files": {**NESTED, ".jq": "def home: 1;\n"}}),
)


# --- regular expressions on text beyond ASCII ---------------------------------


def null_input(*programs, options="-nc"):
    """A row for each program, run without input."""
    return [[options, program] for program in programs]


# A match as offset, length and text.
SHOW = "|[.offset,.length,.string]]"

calls(
    "words beyond ASCII",
    *null_input(
        r'"é"|test("\\w")',
        r'"é"|test("\\W")',
        r'"a\u0304b"|test("^\\w{3}$")',
        r'"x²"|[scan("\\w")]',
        r'"привет мир"|[match("\\w+";"g")' + SHOW,
        r'"naïve café"|[match("\\w+";"g")' + SHOW,
        r'"a\u0304b c"|[match("\\w+";"g")' + SHOW,
        r'"👍 да"|[match("\\w+";"g")' + SHOW,
        r'"日本語 kana かな"|[scan("\\w+")]',
        r'"é"|test("[\\w]"), test("[^\\w]")',
        r'"привет мир"|test("т\\b"), test("и\\b"), test("\\bр")',
        r'"a\u0304b"|[match("\\b";"g").offset]',
        r'"а1б"|[match("\\B";"g").offset]',
        r'"привет мир"|[match("\\bм").offset]',
        r'"\u00a0"|test("\\s"), test("\\S")',
        r'"a\u00a0b\u2003c\u3000d"|[splits("\\s")]',
        r'"a\u0085b\u2028c"|[splits("\\s")]',
        r'"٣४5"|[scan("\\d")]',
        r'"٣"|test("\\D")',
        r'"é"|test("[[:alpha:]]")',
        r'"é1 Я_"|[scan("[[:alnum:]]+")]',
        r'"éÉя Я"|[scan("[[:upper:]]")], [scan("[[:lower:]]")]',
        r'"٣5"|[scan("[[:digit:]]")]',
        r'"\u00a0 "|[scan("[[:space:]]")]',
        r'"«а»!"|[scan("[[:punct:]]")]',
        r'"a_я-б"|[scan("[[:word:]]+")]',
        r'"яf"|[scan("[[:xdigit:]]")]',
        # Without regard to case.
        r'"É"|test("é";"i")',
        r'"é"|test("(?i)É")',
        r'"ПРИВЕТ"|test("привет";"i")',
        r'"ΣΑΣ"|test("σας";"i")',
        r'"ß"|test("ẞ";"i")',
        r'"Straße"|test("STRASSE";"i")',
        r'"ı"|test("I";"i")',
        r'"Привет"|[match("[а-я]+";"gi").string], [match("[а-я]+";"g").string]',
        r'"Ёлка ёж"|[scan("ё\\w+";"i")]',
        r'"ПрИвЕт"|gsub("[ивт]";"-";"i")',
        # Properties.
        r'"é"|test("\\p{L}"), test("\\p{Ll}"), test("\\p{Lu}"), test("\\P{L}"), test("\\p{^L}")',
        r'"Привет, мир 5"|[scan("\\p{L}+")]',
        r'"abc где"|[match("\\p{Cyrillic}+";"g")' + SHOW,
        r'"日本語 kana かな"|[scan("\\p{Han}+")], [scan("\\p{Hiragana}+")]',
        r'"я1"|[scan("\\p{N}")], [scan("\\p{Alpha}")], [scan("\\p{Letter}")]',
        r'"é5"|[scan("[\\p{L}\\d]")]',
        r'"x²"|[scan("\\p{No}")]',
        r'try ("é"|test("\\p{Nope}")) catch "refused"',
        # The other functions.
        r'"имя=Иван"|capture("(?<k>\\w+)=(?<v>\\w+)")',
        r'"имя=Иван"|[match("(\\w+)=(\\w+)").captures[]' + SHOW,
        r'"Привет Мир"|sub("\\w+";"_")',
        r'"Привет Мир"|gsub("\\w";"x")',
        r'"Привет Мир"|gsub("\\p{Lu}";"*")',
        r'"имя фамилия"|gsub("\\b(?<c>\\w)";"<\(.c)>")',
        r'"раз, два;три"|[splits("\\W+")]',
        r'"раз\u00a0 два"|split("\\s+";"g")',
        r'"привет"|test("^.{6}$")',
    ),
)

calls(
    "look-around and back-references",
    *null_input(
        r'"ab ac"|[match("a(?!b)";"g").offset]',
        r'"price 100 usd"|[scan("\\d+(?= usd)")]',
        r'"price $100"|[scan("(?<=\\$)\\d+")]',
        r'"xa ya"|[match("(?<!x)a";"g").offset]',
        r'"ab12"|[scan("(?<!\\d)\\d")]',
        r'"привет"|[match("(?<=р)и").offset]',
        r'"x"|[match("(?=x)";"g")' + SHOW,
        r'"1234567"|gsub("(?<=\\d)(?=(\\d{3})+$)";",")',
        r'"1234567"|gsub("(?<!^)(?=(?:\\d{3})+$)";",")',
        r'"fooBarBaz"|[splits("(?=[A-Z])")]',
        r'"aXbX"|[splits("(?<=X)")]',
        r'"a.b\\.c"|[splits("(?<!\\\\)\\.")]',
        r'"fooBarBaz"|gsub("(?<x>(?<=[a-z])[A-Z])";"_\(.x|ascii_downcase)")',
        r'"qux"|gsub("(?!u)";"-"), sub("(?<=q)";"_")',
        r'"foobar"|capture("(?<a>foo(?=bar))")',
        r'"foobar"|[match("foo(?=(bar))").captures[]' + SHOW,
        r'"p4ss"|test("^(?=.*\\d)(?=.*[a-z]).{4,}$")',
        r'try ("foobar"|test("(?<=fo*)bar")) catch "refused"',
        r'"hello wood"|[match("(\\w)\\1";"g")' + SHOW,
        r'"the the cat"|gsub("\\b(?<w>\\w+) \\k<w>\\b";.w)',
        r'"да да нет"|[match("(\\w+) \\1").string]',
        r'"\"a\" ' + "'b'" + r'"|[match("([\"' + "'" + r'])(.*?)\\1";"g").captures[1].string]',
        r'"Aa"|test("(a)\\1";"i"), test("(a)\\1")',
        r'"a"|test("(a)|b\\1")',
        r'"b"|test("(a)?b\\1")',
        r'try ("ab"|test("\\2(a)")) catch "refused"',
        # What goes with them in the same engine.
        r'"aaa"|[match("a++a")]',
        r'"aaa"|[match("(?>a+)a")]',
        r'"foobar"|[match("foo\\Kbar")' + SHOW,
    ),
)

# --- objects ------------------------------------------------------------------

calls(
    "objects",
    *null_input(
        # The fields are run in their order, the first error or `empty` ends it.
        '{a:error("x"),b:empty}',
        '{a:empty,b:error("x")}',
        '{a:error("x"),b:error("y"),c:error("z")}',
        '{a:1,b:error("y"),c:empty}',
        '{a:1,b:empty,c:error("z")}',
        '{(error("k")):empty}',
        '{(empty):error("v")}',
        '{(error("k")):error("v")}',
        '{a:1,(error("k")):error("v"),c:empty}',
        '{"a\\(error("k"))":empty}',
        '{a:{b:error("x"),c:empty},d:empty}',
        '1 as $x|{$x,b:error("y"),c:empty}',
        'try {a:error("x"),b:empty} catch .',
        '[{a:error("x"),b:empty}?]',
        '{a:(1|halt_error(1)),b:empty}',
        '{a:(1,2),b:(3,4),c:(5,6)}',
        '{("a","b"):(1,2),c:(3,4)}',
        '{"a\\(1,2)":(3,4)}',
        '{a:(1,2),a:(3,4)}',
        '{a:((1,2)|debug),b:((3,4)|debug)}',
        '{a:(1|debug),b:empty}',
        '{(("k"|debug)):(1|debug),b:(2|debug)}',
        '{a:(1,error("x")),b:(3,4)}',
        '{a:(1,2),b:(3,error("x"))}',
        '{a:(1,error("x")),b:(3,error("y"))}',
        '{a:(1,error("x")),b:empty}',
        '{a:(1,empty,2),b:(empty,3)}',
        "first({a:(1,error(\"x\")),b:2})",
    ),
    *[
        on("[1]\n", "-c", program)
        for program in (
            "{a:.x,b:.y}",
            "{x,y}",
            "{y,x}",
            '{"x","y"}',
            "{x,b:empty}",
            "{a:empty,y}",
            "{a:1,b:.y,c:.z}",
            "{(.x):.y}",
            "{(.x):empty}",
            "{(.p,.q):.y}",
            "{a:{x,y},z}",
            "{a:.x?,b:.y}",
        )
    ],
)

calls(
    "has",
    *null_input(
        'null|has("x")',
        "null|has(0)",
        "null|has(null)",
        "null|has(true)",
        "null|has([])",
        "null|has({})",
        'null|has("a","b")',
        "null|has(empty)",
        '[null,{"a":1}]|map(has("a"))',
        '"x"|in(null)',
        '{}|has("x"), has("")',
        "[1]|has(0), has(1), has(-1)",
        "{}|has(null)",
        "[]|has(null)",
        'true|has("x")',
        "1|has(0)",
        '"a"|has(0)',
    ),
)

# --- numbers ------------------------------------------------------------------

calls(
    "computed numbers",
    # In the middle between two spellings of the same length the even one is taken.
    *null_input(
        "1072514571427550 + 0.25",
        "-1072514571427550 - 0.25",
        "1658206780088562.25*1",
        "1658206780088562.75*1",
        "1681132736519232.25*1",
        "2063425964810412.25*1",
        "1499600088061156.25*1",
        "-1173561782139245.25*1",
        "2121579084108304.25/1",
        "2068642206557226 + 0.25",
        "199510275133498.625*1",
        "766307045257628.25*1",
        "579861980742504.25*1",
        "621331792291402.625*1",
        "695723036297309.375*1",
        "1554747876471693.75*1",
        "3784589952053623.5*1",
        "4503599627370496*4+2048",
        "1072514571427550.25|tojson, (.+0|tojson), (.+0|tostring)",
        "[1072514571427550,0.25]|add",
    ),
)

LONG = (
    "416383886348987877E1",
    "-416383886348987877E1",
    "1785921515879.748431",
    "-1785921515879.748431",
    "9007199254740993.0000000001",
    "7832671612327256566",
    "154845364323138968130129",
    "2491059055953261948102346",
    "7792820399451180882797039",
    "51796996260959801389",
    "134909786789221145",
    "587605789985821.936874",
    "612289024478020.246990",
    "3515903440380.096442",
    "456974668318078.281385",
    "1787887910372003177.494854",
    "0.538111574391399726",
    "0.3325545155953900937382166",
    "0.4991909468489748319476",
    "105678675984167131574894e-7",
    "6885679352331549548e33",
    "123456789012345665",
    "123456789012345675",
    "123456789012345685",
    "18446744073709551615",
    "3.14159265358979323846264338327950288",
)

calls(
    "long literals",
    *null_input(*(f"{number} + 0" for number in LONG)),
    *(on(number + "\n", "-c", ". + 0") for number in LONG),
    *null_input(
        "416383886348987877E1, (416383886348987877E1|tojson)",
        "416383886348987877E1|floor",
        "416383886348987877E1 % 1000",
        "[416383886348987877E1]|.[0] * 1",
        '"416383886348987877E1"|tonumber|., . + 0',
        '"[416383886348987877E1]"|fromjson|.[0] + 0',
        "416383886348987877E1 == 4163838863489879000",
        "1785921515879.748431|@text, . * 1",
    ),
    ["-nc", "--argjson", "x", "416383886348987877E1", "$x, $x + 0"],
)

# --- broken values in a sequence ----------------------------------------------

calls(
    "broken sequences",
    *[
        on(text, "-c", "--seq", ".")
        for text in (
            "\x1e[1,}\n[2]\n\x1e[3]\n",
            '\x1e{"a": tru}\n{"b":1}\n',
            "\x1e]\n1\n\x1e[2]\n",
            '\x1e{"a" 1}\n[1]\n\x1e[2]\n',
            "\x1enope [1] [2]\n\x1e[3]\n",
            "\x1e[1,}[2][3]\n",
            '\x1e{,}\n{"b":1}\n{"c":2}\n',
            "\x1e[1] ] [2]\n\x1e[3]\n",
            "\x1e[1 2]\n[4]\n\x1e[3]\n",
            '\x1e"\\x"\n[2]\n\x1e[3]\n',
            "\x1e[1,}\n[2,}\n[3]\n",
            '\x1e{"a": tru, "b": 2}\n{"c":1}\n',
            '\x1e{"a":[1,}\n[2]\n',
            "\x1e[1,}",
            "\x1e[1,}\n[2",
            # These begin with the next mark.
            "\x1e[1,\x1e[2]\n[3]\n",
            '\x1e"a\n\x1e[2]\n',
            "\x1etru\n\x1etrue\n",
            "\x1e[}\n\x1e[1,}\n\x1e[2]\n",
            '\x1e{"a":1,}\n\x1e[3]\n',
            "[1,}\n[2]\n",
        )
    ],
    *[
        on("\x1e[1,}\n[2]\n\x1e[3]\n", *args)
        for args in (
            ("-c", "--seq", "-s", "."),
            ("-c", "--seq", "--stream", "."),
            ("-ec", "--seq", "."),
            ("-nc", "--seq", "[inputs]"),
            ("-nc", "--seq", "[range(3)|try input catch .]"),
        )
    ],
)

# --- arguments that are not UTF-8 ----------------------------------------------

calls(
    "bytes of arguments",
    ["-n", "--arg", "x", b"\xed\xa0\x80", "$x"],
    ["-n", "--arg", "x", b"a\xffb\xc3", "$x"],
    ["-n", "--arg", "x", b"\xf4\x90\x80\x80 \xc0\xaf \xe2\x82", "$x"],
    ["-n", "--args", "$ARGS.positional", b"\xed\xa0\x80"],
    ["-n", "--argjson", "x", b'"\xed\xa0\x80"', "$x"],
    ["-n", b'"\xed\xa0\x80"'],
    unix=True,
)


# --- functions with parameters --------------------------------------------------

ITEMS = '{"id":7,"items":[{"id":7},{"id":8}]}\n'

calls(
    "parameters",
    # `a` beside `$a` is a closure: it runs again, on the input it meets.
    *null_input(
        "def f($a): {x:2} | a; {x:1} | f(.x)",
        "def f($a): {x:2} | $a; {x:1} | f(.x)",
        "def f($a): .+1 | a; 1 | f(.)",
        "def f($a): path(a); {x:1} | f(.x)",
        "def f($a): (a) = 9; {x:1} | f(.x)",
        "def f($a): a|a; {x:{x:4}} | f(.x)",
        "def f($a): $a, a; f(1,2)",
        "def f($a;$b): [$a,$b,a,b]; f(1,2;3,4)",
        "def f($a;$b): [$a,$b]; f(1,2;3,4)",
        "def f($a;b): $a, b; f(1,2;3,4)",
        "def f(a;$b): [a,$b,b]; f(1,2;3,4)",
        "def f($a;b): [$a,a,b]; {x:1,y:2} | f(.x;.y)",
        "def f($a): def g: a; .+1 | g; 1 | f(.*10)",
        "def f($a): 3 as $a | [$a,a]; f(1)",
        "def f($a): reduce (1,2) as $i (0; .+a); 5 | f(.+1)",
        "def f($a): if $a > 0 then $a, f($a-1) else empty end; f(3)",
    ),
    on(ITEMS, "-c", "def p($id): .items[] | select(.id == id); [p(.id)]"),
    on(ITEMS, "-c", "def p($id): .items[] | select(.id == $id); [p(.id)]"),
)

# --- dates ----------------------------------------------------------------------

calls(
    "old dates",
    # Only what jq answers alike on macOS and Linux: `mktime` of these years, the
    # day of the week in some and the width of a year below 1000 are up to the C
    # library.
    *null_input(
        "[-14000000000,-1e10]|map(todate)",
        "[-62135596800,-14000000000,-1e10,-12219292800]|map(gmtime)",
        '"1000-06-15"|strptime("%Y-%m-%d")',
        '"1000-06-15"|strptime("%Y-%m-%d")|strftime("%Y-%m-%d %a %j")',
        '"1000-06-15"|strptime("%Y-%m-%d")|todate',
        # The days about the end of February in the years 4, 1200 and 1500.
        "[-62035977600,-62035891200,-62035804800]|map(gmtime)",
        "[-24293779200,-24293692800]|map(todate)",
        "[-14826758400,-14826672001,-14826672000]|map(todate)",
        '["1200-02-29","1200-03-01","1500-03-01","1600-02-29"][]|strptime("%Y-%m-%d")|strftime("%F %a %j")',
        "[1200,1,29,0,0,0,0,0]|todate",
        "[-11676096000,-2208988800,-1,253402300799]|map(todate)",
    ),
)

LOCAL = '|localtime|strflocaltime("%Y-%m-%dT%H:%M:%S%z")'

calls(
    "zones",
    *[
        (["-nc", program], {"env": {"TZ": zone}})
        for zone in ("Europe/Berlin", "America/New_York", "UTC")
        for program in (
            "1767225600" + LOCAL,
            "1767222000" + LOCAL,
            "1767225661" + LOCAL,
            "1751328000" + LOCAL,
            '1751328000|localtime|strflocaltime("%H:%M %Z")',
            '1751328000|strflocaltime("%H:%M %z %Z")',
            "1767225661.75|localtime",
            "1767225661.123456789|localtime, gmtime",
            "1751328000|localtime|mktime",
        )
    ],
    # The zone of a process on Windows is that of the system.
    unix=True,
)

# --- matches of nothing ---------------------------------------------------------

calls(
    "empty matches",
    # The search goes on in the whole text: `^` holds only at its beginning.
    *null_input(
        r'"  x" | gsub("^ *";"> ")',
        r'"  x" | [splits("^ *")]',
        r'"  x" | [match("^ *";"g")|[.offset,.length]]',
        r'"  a\n  b" | gsub("^ *";"> ")',
        r'"  a" | gsub("\\A *";">")',
        r'"abc" | gsub("^";">"), gsub("^a*";">")',
        r'"ab\n" | [match("$";"g").offset]',
        r'"ab\n" | gsub("$";"!")',
        r'"ab" | [match("$";"g").offset]',
        r'"foo bar" | [match("\\b";"g").offset], gsub("\\b";"|")',
        r'"foo bar" | [match("\\bb*";"g").offset]',
        r'"aab" | [match("(?<=a)";"g").offset]',
        r'"aab" | gsub("(?<=a)x*";"-")',
        r'"aab" | [match("a*";"g")|[.offset,.length]]',
        r'"abc" | [match("";"g").offset], gsub("";"-")',
        r'"é" | [match("$";"g").offset]',
        r'"é" | [match("x*";"g").offset]',
    ),
)

calls(
    "contains",
    *null_input(
        '{"b":2} | contains({"a":null})',
        '{"x":{"b":2}} | contains({"x":{"a":null}})',
        '[{"b":2}] | contains([{"a":null}])',
        '{} | contains({"a":null})',
        '{"a":null} | inside({"b":2})',
        '{"a":null} | contains({"a":null})',
        '{"a":1} | contains({"a":null})',
        '{"b":2} | contains({"a":1})',
    ),
)

# --- what is evaluated first ------------------------------------------------------

RECORDS = '[{"a":"1","b":2},{"a":"x","b":null},{"a":"3","b":4}]\n'

calls(
    "order of evaluation",
    *null_input(
        '"\\(error("x")) \\(empty)"',
        '"\\(empty) \\(error("x"))"',
        '"\\(error("x")) \\(error("y"))"',
        '"\\(1,2) \\(3,4)"',
        '"\\(1|debug) \\(2|debug)"',
        '@base64 "\\(1,2)\\(3,4)"',
        '[1,2,3] | .[error("a"):error("b")]',
        '[1,2,3] | .[error("a"):empty]',
        '[1,2,3] | .[empty:error("a")]',
        "[1,2,3] | .[(0|debug):(1|debug)]",
        "[1,2,3,4] | [.[(0,1):(2,3)]]",
        'error("a") + error("b")',
        'error("a") + empty',
        'empty + error("b")',
        'error("a") < error("b")',
        "(1|debug) + (2|debug)",
        "[(1,2) + (10,20)]",
        'error("a") and error("b")',
        '[range(error("a");error("b"))]',
        '[1] | .[error("i")] = error("v")',
    ),
    *[
        on(RECORDS, "-c", program)
        for program in (
            "[.[]|{a:(.a|tonumber),b:(.b|values)}]",
            ".[]|{a:(.a|tonumber),b:(.b|values)}",
            ".[]|{b:(.b|values),a:(.a|tonumber)}",
            '.[]|"\\(.a|tonumber) \\(.b|values)"',
            ".[]|[(.a|tonumber),(.b|values)]",
            ".[]|(.a|tonumber)+(.b|values)",
        )
    ],
    *[
        on("6 7 8", "-nc", program)
        for program in (
            '"\\(input) \\(input)"',
            '"\\(input)\\(input)\\(input)"',
            "input < input",
            "input == input",
            "input + input",
            "input - input",
            "input * 10 + input",
            "[input,input]",
            "{a:input,b:input}",
            "{(input|tostring):input}",
            "[limit(1;input),input]",
            "[first(input),input]",
            "input as $x | input as $y | [$x,$y]",
            "[range(input;input)]",
            "[1,2,3,4,5,6,7,8,9] | .[input:input]",
        )
    ],
)

calls(
    "break",
    *null_input(
        "[label $x | (1, break $x, 2)?, 6]",
        "[label $x | (1, break $x, 2), 6]",
        "label $x | try (break $x) catch .",
        '[label $x | try (1, break $x, 2) catch "c", 6]',
        "[label $x | (break $x)?, 3]",
        "[label $x | (break $x) // 4, 5]",
        "[label $x | label $y | (1, break $y, 2)?, (break $x)?, 9]",
        "[label $x | [1, break $x]?, 6]",
        "[label $x | reduce (1,2) as $i (0; break $x)?, 6]",
        "[label $x | foreach (1,2) as $i (0; ., break $x)?, 6]",
        "try (label $x | break $x) catch .",
        "[limit(1;1,2)?], [limit(2;(1,2,3)?),7]",
        "[first(range(9))?]",
    ),
)

# --- modules and names ------------------------------------------------------------

MODULES = {
    "d.json": '{"q":1}\n[2]\n',
    "named.jq": "def g: $named; def ok: 1;",
    "data.jq": 'import "d" as $d; def k: $d;',
    "where.jq": "def a: 1;\ndef h: $__loc__;",
    "undefined.jq": "def f: nope; def g: f; def ok: 5;",
    "arity.jq": "def f: nope(1); def ok: 6;",
    "above.jq": 'import "undefined" as u; def ok: u::ok;',
}


def with_modules(*programs, options=()):
    """A row for each program, with the modules beside it."""
    return [(["-nc", "-L", ".", *options, program], {"files": MODULES}) for program in programs]


# The path of a module is absolute, in the way of the system.
WHERE = '[(.file|endswith("where.jq")), .line]'

calls(
    "names in modules",
    *with_modules(
        'import "d" as $d; . as $d | $d::d',
        'import "d" as $d; . as $d | $d::d, $d',
        'import "d" as $d; 7 as $d | [$d,$d::d]',
        'import "d" as $d; def f($d): $d::d; f(1)',
        'import "d" as $d; $d',
        'import "data" as m; m::k',
        f'import "where" as m; m::h | {WHERE}',
        f'include "where"; h | {WHERE}',
        f'import "where" as m; $__loc__, (m::h|{WHERE})',
        'import "named" as m; m::ok',
        'import "named" as m; m::g',
    ),
    *with_modules(
        'import "named" as m; m::g',
        'include "named"; g',
        'import "named" as m; $named | m::g',
        options=("--arg", "named", "v"),
    ),
    *with_modules('import "named" as m; m::g', options=("--slurpfile", "named", "d.json")),
    *with_modules('import "named" as m; m::g', options=("--argjson", "named", "[1]")),
)

calls(
    "undefined names",
    # What nobody calls is not looked at.
    *null_input(
        "def f: nope; 1",
        "def f: nope; f",
        "def f: nope(1); 1",
        "def f: length(1); 1",
        "def f: $nope; 1",
        "def f: $nope; f",
        "def f: m::x; 1",
        "def f: break $x; 1",
        "def f: g; def g: 1; 1",
        "def f: g; def g: 1; f",
        "def f(x): y; 1",
        "def f: map(nope); 2",
        "def f: {(nope):1}; 1",
        'def f: "\\(nope)"; 1',
        "def f: def g: nope; 1; f",
        "def f: def g: nope; g; f",
        "def f: nope; def g: f; 1",
        "def f: nope; def g: f; g",
        "def f: nope; def f: 2; f",
        "def f(x): 1; f(nope)",
        "if true then 1 else nope end",
    ),
    *with_modules(
        'import "undefined" as m; m::ok',
        'import "undefined" as m; m::f',
        'import "undefined" as m; m::g',
        'include "undefined"; ok',
        'include "undefined"; f',
        'import "arity" as m; m::ok',
        'import "above" as m; m::ok',
    ),
    *[(["-nc", program], {"files": {".jq": "def bad: nope; def ok: 5;"}}) for program in ("1", "ok", "bad")],
)

# --- more of regular expressions --------------------------------------------------

calls(
    "empty replacements",
    *null_input(
        '"a-b" | gsub("-"; .nope?)',
        '"a-b" | sub("-"; .nope?)',
        '"a-b" | gsub("-"; null)',
        '"-" | sub("-"; null)',
        '"-" | gsub("^"; null)',
        '"a" | gsub("-"; null)',
        '"a-b" | [gsub("-"; null,"x")]',
        '"a-b-c" | [gsub("-"; "x",null)]',
        '"ab" | gsub("(?<x>z)?b"; .x)',
        '"a-b-c" | [gsub("-"; empty)]',
        '"a-b" | gsub("-"; 1)',
        '"a-b" | gsub("-"; false)',
    ),
)

calls(
    "patterns",
    *null_input(
        r'"a{b" | gsub("{";"")',
        r'"a{b}" | gsub("{b}";"")',
        r'"x{}" | gsub("{}";"")',
        r'"a{2" | test("a{2")',
        r'"a{,x" | test("a{,x")',
        r'"aaa" | [match("a{,2}").length]',
        r'"aaa" | [match("a{,2}";"g")|[.offset,.length]]',
        r'"aa" | test("^a{2}$")',
        r'"a]}" | test("a]}")',
        r'"aab" | [match("(?>a+)b").offset]',
        r'"ab" | test("a(?#note)b")',
        r'"a\tb" | test("a\\011b")',
        r'"a\u0001" | test("\\001")',
        r'"a b" | test("a[ ]b";"x"), test("a b";"x")',
        r'"a#b" | test("a[#]b";"x")',
        r'"ab" | test("a b # c";"x")',
        r'"a b" | test("a\\ b";"x")',
        r'"aab" | [match("a*?";"n").offset]',
        r'"aab" | [match("a??";"gn").length]',
        r'"aab" | [match("a+?";"gn").string]',
        r'"aab" | [match("a*?b";"gn").string]',
        r'"aab" | [match("a*";"gn")|[.offset,.length]]',
    ),
)

calls(
    "constants and paths",
    *null_input(
        "def null: 3; null",
        "def true: 3; true",
        "def false: 3; false",
        "def null: 3; [null,true]",
        "def not: 3; not",
        "null | path(null)",
        "null | [path(null,null)]",
        "null | path(null|.a)",
        "false | path(false)",
        '{"a":null} | path(.a|null)',
        "path(. as $x | $x)",
        '{"a":1} | path(.a|. as $x|$x)',
        "[path(1|empty)]",
        "{} | [path(1|empty)]",
        "path(1)",
        "1 | path(null)",
        'limit("b"; .)',
        '[limit("b"; empty)]',
        "limit([]; 1)",
        "limit({}; 1)",
        "limit(null; 1)",
        "limit(-1; 1)",
        'skip("b"; 1)',
        'nth("b"; 1)',
        '[limit(0; error("x"))]',
    ),
)


# --- what a pattern can hold ------------------------------------------------------

calls(
    "single brackets and short escapes",
    # In single brackets these are the letters of the name and a colon.
    *null_input(
        r'"5" | test("[:digit:]"), test("[[:digit:]]")',
        r'"a1:d g" | [match("[:digit:]";"g").string]',
        r'"5:dт д" | [match("[:digit:]";"g").string]',
        r'"год — dig:" | [match("[:digit:]+";"g").string]',
        r'"a1:l h" | [match("[:alpha:]";"g").string]',
        r'"альфа: alpha" | [match("[:alpha:]+";"g").string]',
        r'"да — a:h" | [match("[:alpha:]";"g").string]',
        r'"a b:s c" | [match("[:space:]";"g").string]',
        r'"a b" | [splits("[:space:]+")]',
        r'"да нет: space" | [match("[:space:]+";"g").string]',
        r'"а — б space" | [match("[:space:]+";"g").string]',
        r'"a, b! punct:" | [match("[:punct:]+";"g").string]',
        r'"a-b:c d" | gsub("[:punct:]";"-")',
        r'"да, нет! c:" | [match("[:punct:]+";"g").string]',
        r'"а — б, cut" | [match("[:punct:]+";"g").string]',
        r'"а — б" | gsub("[:punct:]";"-")',
        # `\x` without digits is an `x`, or the character 0 at the end.
        r'"x" | test("\\x")',
        r'"\u0000" | test("\\x")',
        r'"x{" | test("\\x{")',
        r'"\u0000{" | test("\\x{")',
        r'"a\\x{" | [match("\\x{").offset]',
        r'"x" | test("(?:)+ {0,1}x";"x"), test("(?:)+ {0,1}x")',
        r'"  x" | [match("(?:)+ {0,1}x";"x")|[.offset,.length]]',
        # Two letters are an `ß`, also when one stands in a group.
        r'"Straße" | test("(?:s)s";"i")',
        r'"Straße" | [match("(?:s)s";"i")|[.offset,.length]]',
        r'"Straße" | test("s(?:s)";"i"), test("ss";"i")',
        r'"ẞ" | test("(?:s)s";"i")',
        r'"Straße" | test("(s)s";"i"), test("s{2}";"i"), test("[s]s";"i")',
        r'"STRASSE" | [match("(?:s)s";"i").offset]',
        # The two that dq answers in its own way.
        r'"ab" | [match("(a|b|)+").captures[]|[.offset,.length,.string]]',
        r'"ssß" | test("\\b^[\\w.][^a-z]";"i")',
    ),
)

calls(
    "names in patterns",
    *null_input(
        "[1,2] | . as [$a,$a] | $a",
        "[[1,2],[3,4]] | . as [[$a,$b],[$b,$a]] | [$a,$b]",
        '{"a":1,"b":2} | . as {a:$x,b:$x} | $x',
        '{"a":1,"b":2} | . as {("a"|debug):$x,("b"|debug):$y} | [$x,$y]',
        '{"a":1,"b":2} | . as {("a","b"):$x,("a","b"):$y} | [$x,$y]',
        '{"a":1,"b":"x"} | . as {a:[$a],b:[$b]} | $a',
        '[1,"x"] | . as [[$a],[$b]] | $a',
        "{(1):2}",
    ),
)

# --- objects by number --------------------------------------------------------------

# What a program can ask of an object, with its input.
OBJECTS = (
    ('{"id":1,"n":{"b":2,"c":[3,4]}}', '{id,b:.n.b,c:.n.c[1],d:"k",e:.}'),
    ('{"a":1}', "{a,b:.x.y,c:(.a+1)}"),
    ('{"a":1}', "{a,b:.a.x}"),
    ('{"a":1}', '{b:.a.x,c:error("y")}'),
    ('{"a":1}', '{c:error("y"),b:.a.x}'),
    ('{"a":1}', "{b:.a.x,c:empty}"),
    ('{"a":1}', "{c:empty,b:.a.x}"),
    ('{"a":1}', "{b:(.a.x)?,c:1}"),
    ('{"a":1}', "try {a:.a.b.c} catch ."),
    ('{"a":1}', "{a:(.a,2),b:(3,4),c:.a}"),
    ('{"a":1}', "{a:(.a,empty),b:(empty,4)}"),
    ('{"a":1}', '{a:(.a,error("x")),b:(3,4)}'),
    ('{"a":[1,2]}', "{x:.a[],y:.a[]}"),
    ('{"a":1}', "5 as $x | 6 as $y | {$x,$y,z:$x,a}"),
    ('{"a":1}', "5 as $x | {$x,x:2}, {x:2,$x}"),
    ('{"a":1}', ". as $o | {$o,b:$o.a,c:$o.b.c}"),
    ('{"a":1}', ". as $o | {b:$o.a.x}"),
    ('{"k":"key","v":[1,2]}', '{(.k):.v,(.k+"2"):.v[0]}'),
    ('{"k":["a","b"]}', "{(.k[]):.k[]}"),
    ('{"k":1}', "{(.k):2}"),
    ('{"k":null}', "{a:1,(.k):2}"),
    ('{"k":"a"}', "{(.k):1,a:2}, {a:2,(.k):1}"),
    ('{"a":"x"}', '{"\\(.a)y":1,"z\\(.a)":.a}'),
    ('{"b":1,"a":2}', '{b,a,"c d":3,"e":.b,@base64 "x":4}'),
    ('{"a":{"b":{"c":1}}}', "{a:{b:{c:.a.b.c,d:.a.b},e:[.a.b.c]},f:{}}"),
    ('{"a":{"b":1}}', "{x:{y:(.a.b,2)},z:{w:(3,4)}}"),
    ('{"a":1}', "{x:{y:.a.b},z:1}"),
    ('{"a":1}', "{a:.a,b:{c:empty}}"),
    ('[{"a":1},{"a":2,"b":3}]', "map({a,b})"),
    ('[{"a":1},5]', ".[]|{a}"),
    ('[{"a":1},5]', "map({a}?)"),
    ('{"a":1}', "{a:.a,b:.a} | .a = 5"),
    ('{"a":1}', "path({a}.a)"),
    ('{"a":1}', "{a:(.a as $q|$q+1),b:(def f: 3; f)}"),
    ('{"a":[1,2,3]}', "{l:.a[1:],n:.a[-1],m:.a[7]}"),
    ('{"a":{"b":1}}', "[path(.a.b)], (.a.b |= .+1), (.a.c.d = 2), del(.a.b)"),
    ('{"a":{"b":1}}', "path(.a.b.c), .a.b.c?, .a.b.c"),
)

# So many objects and paths of its own has a program before the one in question.
MANY = 40
BEFORE = f"[{','.join(f'{{n:{n},v:.v.p{n}.q}}' for n in range(MANY))}]"

calls("fields of objects", *(on(given + "\n", "-c", program) for given, program in OBJECTS))

calls(
    "many objects and paths",
    on(f'{{"v":{{{",".join(f'"p{n}":{{"q":{n * n}}}' for n in range(MANY))}}}}}\n', "-c", BEFORE),
    on('{"v":{"p31":{"q":"a"},"p32":{"q":"b"},"p33":{"q":"c"}}}\n', "-c", BEFORE + "[31:34]"),
    on('{"v":{"p38":1}}\n', "-c", BEFORE),
    on("{}\n", "-c", "[" + ",".join(f"(.v.p{n}.q = {n} | .v)" for n in range(MANY)) + "]"),
    *(on(given + "\n", "-c", f"([{BEFORE}?] | length), ({program})") for given, program in OBJECTS),
)


# --- names that stand twice in a pattern --------------------------------------------

ABC = '{"a":1,"b":2,"c":3}\n'
DEEP = '{"a":{"p":1,"q":2},"b":3}\n'
PAIRS = '[{"a":1,"b":2},{"a":3,"b":4}]\n'

calls(
    "repeated names",
    # The first field of an object gives the value, the last item of an array.
    *[
        on(ABC, "-c", program)
        for program in (
            ". as {b:$x,a:$x} | $x",
            ". as {a:$x,b:$x,c:$x} | $x",
            '. as {"a":$x,"b":$x} | {$x}',
            ". as {$a,b:$a} | $a",
            ". as {b:$a,$a} | $a",
            ". as {$a,$b,c:$a} | [$a,$b]",
            ". as {$a:$x,b:$x} | [$a,$x]",
            '. as {("a","b"):$x,c:$x} | $x',
            '. as {c:$x,("a","b"):$x} | $x',
            "def f: . as {a:$x,b:$x} | $x; f",
            "reduce . as {a:$x,b:$x} (0; .+$x)",
            "reduce (.,.) as {$a,b:$a} (0; .*10+$a)",
            "foreach . as {a:$x,b:$x} (0; .+$x; [.,$x])",
            '[foreach (.,{"a":7,"b":8}) as {a:$x,b:$x} (0; .+$x)]',
        )
    ],
    on(DEEP, "-c", ". as {a:{p:$x,q:$x},b:$x} | $x"),
    on(DEEP, "-c", ". as {b:$x,a:{p:$x,q:$x}} | $x"),
    on('{"a":[1],"b":2}\n', "-c", ". as {a:[$x],b:$x} | $x"),
    on('{"a":1,"b":[2]}\n', "-c", ". as {a:$x,b:[$x]} | $x"),
    on('{"a":[1,2],"b":[3,4]}\n', "-c", ". as {a:[$x,$x],b:[$x,$x]} | $x"),
    on('{"a":[1,2]}\n', "-c", ". as {$a:[$a,$b]} | [$a,$b]"),
    on('{"a":[1,2]}\n', "-c", ". as {$a:[$b,$a]} | [$a,$b]"),
    on(PAIRS, "-c", ". as [{a:$x,b:$x},{a:$x,b:$x}] | $x"),
    on(PAIRS, "-c", ". as [{a:$x},{a:$x}] | $x"),
    on("[[1,2],[3,4]]\n", "-c", "reduce .[] as [$x,$x] (0; .*10+$x)"),
    on("[[1,[2]],3]\n", "-c", ". as [[$x,[$x]],$x] | $x"),
)

calls(
    "order in array patterns",
    # An array is taken apart from its last item to the first, an object from
    # its first field on.
    *null_input(
        '[1,"x"] | . as [{a:$a},{b:$b}] | $a',
        "[1,2] | . as [[$a],{b:$b}] | $a",
        '[1,"x",true] | . as [[$a],[$b],[$c]] | $a',
        '[[1,"x"]] | . as [[[$a],[$b]]] | $a',
        '{"a":[1,"x"]} | . as {a:[[$a],[$b]]} | $a',
        'try ([1,"x"] | . as [[$a],[$b]] | $a) catch .',
        'reduce [1,"x"] as [[$a],[$b]] (0; $a)',
        'foreach [1,"x"] as [[$a],[$b]] (0; $a)',
        '[1,{"a":1}] | . as [{(error("p")):$a},{(error("q")):$b}] | $a',
        '[{},{}] | . as [{("a"|debug):$a},{("b"|debug):$b}] | $a',
        PAIRS.strip() + ' | . as [{("a","b"):$x},{("a","b"):$y}] | [$x,$y]',
        "[1,[2]] | . as [[$a],[$b]] | $a",
        '{"a":{"p":1},"b":2} | . as {a:{p:[$x]},b:{q:$y}} | $x',
    ),
)

# --- comparison of long numbers -------------------------------------------------------

LONG_ID = '{"id":2547190522391229695}\n'

calls(
    "literals and computed numbers",
    # Beside a computed number a literal is the double it would be computed as.
    on(LONG_ID, "-c", "(.id*1) as $x | select(.id==$x)"),
    on(LONG_ID, "-c", "(.id*1) as $x | [.id==$x, .id!=$x, .id<$x, .id>$x, .id<=$x, .id>=$x]"),
    *[
        on(number + "\n", "-c", program)
        for number in ("2547190522391229695", "-2547190522391229695", "1234.123456789012345678", "9007199254740993")
        for program in (
            "[.==(.+0), .<(.+0), .>(.+0)], ([.,.+0]|unique, sort, min, max)",
            "[.]-[.+0], ([.]|index(.[0]+0), contains([1*.[0]])), {a:.} == {a:(.+0)}",
        )
    ],
)

NEAR = "[1234.123456789012345678,1234.123456789012345679]\n"
TURNED = "[1234.123456789012345679,1234.123456789012345678]\n"

calls(
    "literals and literals",
    # Two literals are compared as they are written, to the last digit.
    *[
        on(NEAR, "-c", program)
        for program in (
            "unique",
            "[.[0]==.[1], .[0]!=.[1], .[0]<.[1], .[0]>.[1], .[0]<=.[1], .[0]>=.[1]]",
            ". - [.[0]]",
            "group_by(.)",
            "to_entries | group_by(.value) | length",
            "[.[]|{k:.}] | unique_by(.k)",
            "index(.[1]), rindex(.[0])",
            "indices(.[1]), indices([.[1]])",
            "sort_by(-.)",
            "map(-.) | unique",
            "map(abs) | unique",
            "map(tojson|tonumber) | unique",
            "tojson | fromjson | unique",
            ".[:1] | contains([1234.123456789012345679])",
            ".[0] | contains(1234.123456789012345679)",
            "[.[1]] | inside([1234.123456789012345678])",
            ".[1] | IN(1234.123456789012345678)",
            ".[0] as $a | .[1] | IN($a)",
            "{a:.[0]} == {a:.[1]}, [.[0]] == [.[1]], [.[0]] < [.[1]]",
            "bsearch(1234.123456789012345678), bsearch(1234.123456789012345679)",
            ".[:1] | bsearch(1234.123456789012345679)",
            "map(select(. == 1234.123456789012345678))",
            ".[0] as $x | del(.[]|select(.==$x))",
            "[paths(. == 1234.123456789012345679)]",
            "map(. == 1234.12345678901235)",
            "[.[0],.[1]*1] | unique",
            ".[0] - .[1]",
            ".[0] == 1234.1234567890123456780",
        )
    ],
    *[on(TURNED, "-c", program) for program in ("sort", "unique", "min", "max", "sort_by(.)", "min_by(.), max_by(.)")],
    on("[5E-400,0]\n", "-c", "min, .[0]>0"),
    on("[5E-400,0]\n", "-c", "max, sort, unique, .[0]==0, .[0]<0"),
    on("[-5E-400,0]\n", "-c", "min, .[0]<0"),
    on("[1e-1000,2e-1000]\n", "-c", "unique, .[0]<.[1]"),
    on("[1E1000,2E1000]\n", "-c", "unique, .[0]<.[1], max"),
    on("5E-400\n", "-c", "abs, .*1, .==0"),
    on("-5E-400\n", "-c", "abs"),
    on("-1E-1000\n", "-c", "abs, (abs>0), .<0"),
    on("-0.0000000000000000000001\n", "-c", "abs"),
    on("[1.0,1,1.00]\n", "-c", "unique, .[0]==.[1]"),
    on("[-0,0]\n", "-c", "unique, .[0]==.[1], .[0]<.[1], sort"),
    on("[10000000000000000000000001,1.0000000000000000000000001e25]\n", "-c", "unique, .[0]==.[1]"),
    on("1\n", "-c", ". == 1.00000000000000000001"),
    *null_input("[9007199254740993,9007199254740992] | unique, .[0]==.[1]"),
)


def near_pairs(count):
    """Pairs of numbers of 18 to 25 digits, the same or a few units of the last
    digit apart, whole and with a fraction by turns."""
    pick = random.Random(11)
    for turn in range(count):
        digits = "".join(pick.choice("123456789") for _ in range(pick.randint(18, 25)))
        pair = [digits, str(int(digits) + pick.choice((0, 1, -1, 2, 10)))]
        if turn % 2:
            point = pick.randint(1, 17)
            pair = [f"{number[:point]}.{number[point:]}" for number in pair]
        yield pair


calls(
    "random long numbers",
    *(
        on(f"[{one},{other}]\n", "-c", "[.[0]==.[1], .[0]<.[1], .[0]>.[1]], unique, sort, min, max")
        for one, other in near_pairs(80)
    ),
    *(
        on(f"[{one},{other}]\n", "-c", "map([.==(.+0), .<(.+0), .>(.+0)]), map([.,.+0]|unique|length)")
        for one, other in near_pairs(80)
    ),
)

# --- the last number of a sequence ------------------------------------------------------

calls(
    "last numbers of a sequence",
    # With `--stream` a number at the end is a value, without it a cut one.
    *[
        on(text, *options)
        for text in (
            "\x1e[1]\n\x1e2 3",
            "\x1e2 3",
            "\x1e2",
            "\x1e[1] 2",
            '\x1e"a" 3',
            '\x1e{"a":1} 2',
            "\x1e2 3\n\x1e4",
            "\x1e2 3\n",
        )
        for options in (
            ("-c", "--seq", "--stream", "."),
            ("-nc", "--seq", "--stream", "[inputs]"),
            ("-c", "--seq", "."),
        )
    ],
)

# --- a variable named as the place --------------------------------------------------------

calls(
    "the place as a name",
    # `$__loc__` is the place in the program, whatever has its name.
    *[
        ["-nc", option, "__loc__", "3", program]
        for option, program in (
            ("--arg", "$__loc__"),
            ("--argjson", "$__loc__, 1"),
            ("--arg", "$ARGS.named, $__loc__.line"),
            ("--arg", "{$__loc__}"),
            ("--arg", '"\\($__loc__)"'),
            ("--arg", "def f: $__loc__;\nf,\n$__loc__"),
        )
    ],
    *null_input("3 as $__loc__ | $__loc__", "def f($__loc__): $__loc__; f(3)", "3 as $ENV | $ENV"),
    ["-nc", "--arg", "ENV", "3", "$ENV | type"],
    ["-nc", "--arg", "ARGS", "3", "$ARGS"],
)


# --- alternatives as paths --------------------------------------------------------------

HOLES = "[3,null,false,2]\n"
NOTHINGS = '{"a":null,"b":false,"c":1}\n'

calls(
    "alternatives as paths",
    # Only the paths to values count that are neither null nor false.
    *[
        on(HOLES, "-c", program)
        for program in (
            "(.[] // .[0]) |= 9",
            "(.[] // .[0]) = 9",
            "(.[] // .[0]) += 1",
            "[path(.[] // .[0])]",
            "del(.[] // .[0])",
            "(.[1] // .[2]) |= 9",
            "(.[1:3][] // .[0]) |= 9",
            ".[] //= 9",
        )
    ],
    *[
        on(NOTHINGS, "-c", program)
        for program in (
            "[path((.a,.b,.c) // .d)]",
            "[path((.a,.b) // .d)]",
            "limit(1; path((.a,.c,.b) // .d))",
            "[path(.a // (.b,.c))]",
            "[path(empty // .c)]",
            '[path(.c // error("x"))]',
            '[path(error("x") // .c)]',
            "path(.a // 1)",
            "del(.a // .b)",
            "del(.c // .b)",
            "(.a // .b // .c) |= 5",
            "(.a // .d.e) |= 5",
            "(.a // .b) |= empty",
            ".a //= 5",
            ".b //= (1,2)",
            ".d //= .c",
            "(.a,.c) //= 7",
        )
    ],
)

# --- the start of reduce and foreach -----------------------------------------------------

calls(
    "start of reduce and foreach",
    # First the start value, then the source, and the source again for the next.
    *null_input(
        "reduce (1|debug) as $i ((2|debug); .+$i)",
        "reduce ((1,2)|debug) as $i ((10,20)|debug; .+$i)",
        "[foreach ((1,2)|debug) as $i ((10,20)|debug; .+$i)]",
        "[reduce (1,2) as $i ((10,20); .+$i)]",
        "[foreach (1,2) as $i ((10,20); .+$i; [$i,.])]",
        "reduce empty as $i (3; 4)",
        "reduce (1,2) as $i (empty; .+$i)",
        "[foreach (1,2) as $i (empty; .+$i)]",
        "reduce (1,2) as $i (0; empty)",
        'reduce error("s") as $i (error("i"); .)',
        'foreach error("s") as $i (error("i"); .)',
        'reduce error("s") as $i (empty; .)',
        'foreach error("s") as $i (empty; .)',
        'reduce empty as $i (error("i"); .)',
        'reduce error("s") as $i (0|debug; .)',
        'reduce (1,error("s")) as $i (0; .+$i)',
        'foreach (1,error("s")) as $i (0; .+$i)',
        'reduce (1,2) as $i ((1,error("i")); .+$i)',
        'foreach (1,2) as $i ((1,error("i")); .+$i)',
    ),
    *[
        on("6 7 8 9", "-nc", program)
        for program in (
            "reduce input as $i (input; [.,$i])",
            "foreach input as $i (input; [.,$i])",
            "reduce (input,input) as $i ((input|debug); .*10+$i)",
            "[reduce input as $i ((0,100); .+$i)]",
            "[foreach inputs as $i ((0,100); .+$i)]",
            "[foreach (input,input) as $i (input; .+$i)]",
            "reduce inputs as $i (input; .+$i)",
            "foreach inputs as $i (input; .+$i)",
            "[foreach inputs as $i ((input,input); .+$i)]",
            "reduce input as $i (0; .+$i+input)",
        )
    ],
)

# --- updates without a value ---------------------------------------------------------------

calls(
    "updates without a value",
    # The place goes when all paths are done; a later path still meets null there.
    on(
        '{"a":{"n":"1","b":{"n":"2"}}}\n',
        "-c",
        "(.. | objects | select(.n)) |= select(.n | tonumber > 1)",
    ),
    *[
        on('{"a":{"b":"x"}}\n', "-c", program)
        for program in (
            '.. |= (if type=="object" then empty else ascii_upcase end)',
            ".. |= empty",
            ". |= empty",
            "(.a,.a.b) |= empty",
            "(.a.b,.a) |= empty",
            '(.a,.a.b) |= (if type=="object" then empty else "u" end)',
        )
    ],
    *[
        on(ABC, "-c", program)
        for program in (
            "(.a,.b) |= empty",
            "(.b,.a,.c) |= empty",
            "(.a,.a) |= empty",
            ".[] |= empty",
            ".[] |= select(.>1)",
            "(.a,.b) |= (select(.>1)|.*10)",
            '(.a,error("p"),.b) |= empty',
        )
    ],
    *[
        on("[1,2,3,4,5]\n", "-c", program)
        for program in (
            "(.[0],.[1]) |= empty",
            "(.[3],.[1]) |= empty",
            "(.[0],.[0]) |= empty",
            "(.[-1],.[-2]) |= empty",
            "(.[0],.[4],.[7]) |= empty",
            ".[1:3] |= empty",
            "(.[1:3],.[0]) |= empty",
            ".[] |= empty",
            ".[] |= select(.%2==0)",
        )
    ],
    *[
        on("[[1,2],[3,4]]\n", "-c", program)
        for program in ("(.[0],.[0][0]) |= empty", ".[][] |= empty", "(.[][0]) |= empty", "(.[0][0],.[1]) |= empty")
    ],
)

# --- labels ----------------------------------------------------------------------------------

calls(
    "labels",
    # A caught break is an object with the number of its label.
    *null_input(
        "label $x | label $y | try (break $x) catch .",
        "label $x | label $y | try (break $y) catch .",
        "label $x | label $y | (try (break $x) catch .), (try (break $y) catch .)",
        "label $x | label $x | try (break $x) catch .",
        "def f: label $x | try (break $x) catch .; f, f",
        "def f(g): label $x | (try g catch .), (try (break $x) catch .); label $y | f(break $y)",
        "def r($n): label $x | if $n==0 then try (break $x) catch . else r($n-1) end; r(3)",
        "[range(2) as $i | label $x | try (break $x) catch .]",
        # Raised again it ends its label, and no other.
        "[label $x | try (break $x) catch error(.), 6]",
        "[label $x | (1, (try (break $x) catch error(.)), 2), 6]",
        "[label $x | (try (break $x) catch (.,error(.))), 5]",
        "[(label $x | label $y | (try (break $x) catch error(.)), 7), 8]",
        "[(label $x | (label $y | (1,(try (break $y) catch error(.)),2)), 3), 4]",
        "[(label $x | (label $y | (1,(try (break $x) catch error(.)),2)), 3), 4]",
        "def f: label $x | (1,(try (break $x) catch error(.)),2); [f,f]",
        "[label $x | try (try (break $x) catch error(.)) catch .]",
        '[label $x | (1, error({"__jq":0}), 2)]',
        'label $x | error({"__jq":5})',
        'error({"__jq":0})',
    ),
    on("1 2 3", "-c", "label $x | try (break $x) catch ."),
)

# --- values that contain or are no path ------------------------------------------------------

calls(
    "contains of other kinds",
    # Two booleans are of different kinds for `contains`, but not inside others.
    *null_input(
        "true | contains(false)",
        "false | contains(true)",
        "false | inside(true)",
        "true | contains(true)",
        "false | contains(false)",
        "null | contains(false)",
        '"a" | contains(1)',
        '1 | contains("a")',
        "[1] | contains(1)",
        '[1] | contains({"a":1})',
        "[true] | contains([false])",
        '{"a":true} | contains({"a":false})',
        '{"a":[true]} | contains({"a":[false]})',
        '["a"] | contains([1])',
        '{"a":"x"} | contains({"a":1})',
        '[[1]] | contains([{"a":1}])',
    ),
)

calls(
    "paths through functions",
    # A new value has no path, also when it is the same as the old one.
    on("1\n", "-c", "path(floor)"),
    on("1\n", "-c", "path(length)"),
    on("1\n", "-c", "path(1)"),
    *[
        on(given + "\n", "-c", program)
        for given, program in (
            ('{"n":1}', "path(.n|floor)"),
            ('{"n":1}', "(.n|floor) |= 9"),
            ('{"n":1}', "path(.n|length)"),
            ('{"n":1}', "path(.n|abs), path(.n|tonumber)"),
            ('{"n":1.5}', "path(.n|floor)"),
            ('{"n":1.5}', "(.n|floor) |= 9"),
            ('{"n":1.5}', "del(.n|floor)"),
            ('{"n":1.5}', "path(.n|floor|.a)"),
            ('{"n":1.5}', "path(.n|tostring)"),
            ('{"n":"s"}', "path(.n|tostring)"),
            ('{"n":"s"}', "(.n|tostring) |= 9"),
        )
    ],
)

# --- the rest ----------------------------------------------------------------------------------

calls(
    "cut byte order marks",
    # The first bytes of a mark are passed over in a sequence, elsewhere an error.
    *[
        on(text, *options)
        for text in (b"\xef\xbb[1]\n", b"\xef[1]\n", b"\xef\xbb[1]\n\x1e[2]\n", b"\xef\xbb\x1e[1]\n", b"\xef\xbb\xbf[1]\n")
        for options in (("-c", "--seq", "."), ("-nc", "--seq", "[inputs]"), ("-c", "."))
    ],
)

calls(
    "constant keys and empty rounds",
    *null_input(
        "{(1): 2}",
        "{a:1,(1): 2}",
        "{(null): 2}",
        "{(1,2): 2}",
        r'"ab" | [match("([a-z]|)*").captures[]|[.offset,.length,.string]]',
        r'"ab" | [match("([a-z]|)*";"g")|[.offset,.length]]',
    ),
)


# --- binary search ------------------------------------------------------------------------------

calls(
    "binary search",
    # Which of several equal items is found depends on where the search looks.
    *[
        on(given + "\n", "-c", program)
        for given, program in (
            ("[]", "bsearch(1), bsearch(null)"),
            ("[1]", "bsearch(0,1,2)"),
            ("[1,1]", "bsearch(0,1,2)"),
            ("[1,1,1]", "bsearch(0,1,2)"),
            ("[1,1,1,1]", "bsearch(1)"),
            ("[1,1,2,2,2,3]", "bsearch(0,1,1.5,2,2.5,3,4)"),
            ("[1,2,2]", "bsearch(1,2,3)"),
            ("[1,1,2]", "bsearch(1,2,3)"),
            ("[0,2,4,6,8]", "[bsearch(range(-1;10))]"),
            ("[0,2,4,6]", "[bsearch(range(-1;8))]"),
            ("null", "[range(2;20) as $n | [range($n)|1] | bsearch(1)]"),
            ("null", "[range(2;20) as $n | [range($n)|./3|floor] | [bsearch(range(-1;8))]]"),
            ("null", "[range(1000)|./7|floor] | [bsearch(0,1,50,71,99,142,143)]"),
            ("null", "[range(100)|if .<60 then 1 else 2 end] | [bsearch(0,1,1.5,2,3)]"),
            ("[1,2,3]", "bsearch(nan)"),
            ("null", "[nan,nan,1,2] | bsearch(nan), bsearch(1), bsearch(null)"),
            ("null", "[nan] | bsearch(nan), bsearch(0)"),
            ("null", "[null,nan,nan,nan,0] | bsearch(nan), bsearch(null), bsearch(0)"),
            ('[null,false,true,0,1,"a","b",[],[1],{},{"a":1}]', "[bsearch(.[])]"),
            ('[null,false,true,0,1,"a","b",[],[1],{},{"a":1}]', '[bsearch(-1,0.5,"","ab",[0],[2],{"a":0},{"b":0})]'),
            ('[null,null,false,false,"a","a","a"]', '[bsearch(null,false,true,0,"a","b")]'),
            ('["a","a","b","b","b","ä","ä"]', '[bsearch("","a","aa","b","c","ä","я")]'),
            ("[[1],[1],[1,2],[1,2],[2]]", "[bsearch([],[1],[1,1],[1,2],[2],[3])]"),
            ('[{"a":1},{"a":1},{"a":2},{"b":0},{"a":1,"b":2}]', '[bsearch({},{"a":1},{"a":2},{"b":0},{"a":1,"b":2},{"c":0})]'),
            ("[1.0,1,1.00,2]", "bsearch(1), bsearch(1.0), bsearch(2)"),
            ("[-0,0,0]", "bsearch(0), bsearch(-0)"),
            ("[3,1,2]", "[bsearch(1,2,3)]"),
            ("[1,1,2]", "[bsearch(1,1,2)], [bsearch(empty)]"),
            ("[1,1,2]", 'bsearch(error("x"))'),
            ('"abc"', 'bsearch("b")'),
            ("null", "bsearch(1)"),
            ('{"a":1}', "bsearch(1)"),
            ("5", "try bsearch(1) catch ."),
        )
    ],
)

# --- groups of long numbers ------------------------------------------------------------------------

# Two literals differ, and both are the same as the computed number between them.
# So how they are sorted is up to the C library: only what jq answers alike on
# macOS and Linux is here.
NOT_ONE_ORDER = (
    "[100000000000000000002, (100000000000000000000+0), 100000000000000000001]",
    "[100000000000000000001, (100000000000000000000+0), 100000000000000000002]",
    "[(100000000000000000000+0), 100000000000000000002, 100000000000000000001]",
    "[100000000000000000002, 100000000000000000001, (100000000000000000000+0)]",
    "[9007199254740993, (9007199254740992+0), 9007199254740992]",
    "[1234.123456789012345679, 1234.123456789012345678, (1234.123456789012345678+0), 1234.123456789012345679]",
    "[(100000000000000000000+0), 100000000000000000001, (100000000000000000000+0), 100000000000000000001]",
)

calls(
    "groups of long numbers",
    *null_input(
        *(
            f"{numbers} | {program}"
            for numbers in NOT_ONE_ORDER
            for program in (
                "group_by(.)",
                "unique",
                "unique_by(.)",
                "sort, min, max",
                "[.[]|{k:.}] | group_by(.k), unique_by(.k)",
            )
        )
    ),
)

# --- labels with and without try ----------------------------------------------------------------------

calls(
    "labels without try",
    *null_input(
        "[label $x | 1, break $x, 2]",
        "[label $x | (1, break $x, 2)], 3",
        "[label $x | label $y | 1, break $y, 2]",
        "[label $x | (label $y | 1, break $x, 2), 3]",
        "[label $x | (label $y | 1, break $y, 2), 3]",
        "[range(5) | label $x | if . == 2 then break $x else . end]",
        "[label $x | range(5) | if . == 2 then break $x else . end]",
        "def f(g): label $x | g, 9; [label $x | f(1, break $x, 2), 3]",
        "[label $x | foreach range(9) as $i (0; .+$i; if . > 5 then ., break $x else . end)]",
        "label $x | reduce range(9) as $i (0; if $i == 3 then break $x else .+$i end)",
        "[limit(3; range(9))], first(range(5;9)), [limit(0; 1)], isempty(empty)",
        "[label $x | (try error(1) catch .), break $x, 2]",
        "label $x | break $x",
        "[label $x | [1, break $x]], 4",
    ),
)


def text_or_bytes(data):
    """JSON holds text; what is not UTF-8 is a list of its bytes."""
    try:
        return data.decode()
    except UnicodeDecodeError:
        return list(data)


def run(args, stdin, cwd, env):
    env = {**ENV, "HOME": str(cwd), **env}
    done = subprocess.run([JQ, *args], input=stdin, cwd=cwd, env=env, capture_output=True, timeout=60)
    # The real spelling first: the other may be its suffix.
    stdout, stderr = done.stdout, done.stderr
    for root in (os.path.realpath(cwd).encode(), str(cwd).encode()):
        stdout, stderr = stdout.replace(root, b"ROOT"), stderr.replace(root, b"ROOT")
    return done.returncode, stdout, stderr


def as_bytes(value):
    return value.encode() if isinstance(value, str) else value


def record_call(call):
    with tempfile.TemporaryDirectory() as root:
        for name, contents in call.get("files", {}).items():
            path = pathlib.Path(root, name)
            if contents is None:
                path.mkdir(parents=True)
                continue
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_bytes(as_bytes(contents))
        stdin = as_bytes(call.get("stdin", ""))
        code, stdout, stderr = run(call["args"], stdin, root, call.get("env", {}))
    row = {**call, "args": [text_or_bytes(as_bytes(arg)) for arg in call["args"]]}
    if "stdin" in row:
        row["stdin"] = text_or_bytes(stdin)
    if "files" in row:
        row["files"] = {n: c if c is None else text_or_bytes(as_bytes(c)) for n, c in row["files"].items()}
    return {**row, "code": code, "stdout": text_or_bytes(stdout), "stderr": text_or_bytes(stderr)}


def skipped(line):
    """Whether jq's own reader takes `line` for a separator."""
    return line.lstrip(" \t")[:1] in ("", "#")


def upstream_cases(path):
    """The cases of a test file: the line and the text of the program, the
    input, the expected values; None in place of the input for a program that
    must not compile."""
    lines = iter(enumerate(path.read_text(newline="\n").removesuffix("\n").split("\n"), 1))
    must_fail = False
    for number, line in lines:
        if skipped(line):
            continue
        if line in ("%%FAIL", "%%FAIL IGNORE MSG"):
            must_fail = True
            continue
        rest = []
        for _, other in lines:
            if len(rest) > 0 or must_fail:
                if skipped(other):
                    break
            rest.append(other)
        yield number, line, (None if must_fail else rest[0]), rest[1:]
        must_fail = False


def record_upstream(case):
    name, number, program, given, expected = case
    where = f"{name}:{number}"
    with tempfile.TemporaryDirectory() as root:
        args = ["-c", "-L", str(HERE / "upstream/modules"), "--", program]
        code, stdout, _ = run(args, as_bytes((given or "null") + "\n"), root, {})
        got = stdout.decode().split("\n")[:-1]
        if given is None:
            same = code == 3
        else:
            pairs = "[" + ",".join(f"[{a},{b}]" for a, b in zip(got, expected)) + "]"
            check = subprocess.run([JQ, "-e", "all(.[]; .[0] == .[1])"], input=pairs.encode(), capture_output=True)
            same = len(got) == len(expected) and check.returncode == 0
    if not same:
        line = f"{where}: jq gives {got} (exit {code}), its test expects {expected}: {program}"
        print(line if len(line) < 400 else line[:400] + "...")
    return {"at": where, "code": code, "stdout": text_or_bytes(stdout)}


def as_json(row):
    """`row` on one line, with nothing in it that cannot be seen."""
    text = json.dumps(row, ensure_ascii=False)
    return "".join(c if c.isprintable() else json.dumps(c)[1:-1] for c in text)


def write(name, rows):
    lines = ",\n".join(map(as_json, rows))
    (HERE / name).write_text(f"[\n{lines}\n]\n", newline="\n")
    print(f"{name}: {len(rows)}")


def main():
    version = subprocess.run([JQ, "--version"], capture_output=True, text=True, check=True).stdout.strip()
    if version != VERSION:
        sys.exit(f"record.py: this is {version}, the recordings are of {VERSION}")
    cases = [
        (path.name, *case) for path in sorted((HERE / "upstream").glob("*.test")) for case in upstream_cases(path)
    ]
    with ThreadPoolExecutor() as pool:
        write("calls.json", list(pool.map(record_call, CALLS)))
        write("upstream.json", list(pool.map(record_upstream, cases)))


if __name__ == "__main__":
    main()
