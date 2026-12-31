# What of jq's library is no native. The engine gets this as it is, so sums,
# indices and updates are written as calls of the natives they stand for.

# Values and selection
def error(msg): msg as $m | _error($m);
def select(f): if f then . else empty end;
def map(f): [.[] | f];
def map_values(f): _modify_items(f);
def abs: if _lt(0) then _neg else . end;
def arrays: select(type == "array");
def objects: select(type == "object");
def iterables: select(type | . == "array" or . == "object");
def booleans: select(type == "boolean");
def numbers: select(type == "number");
def normals: select(isnormal);
def isfinite: type == "number" and (isinfinite | not);
def finites: select(isfinite);
def strings: select(type == "string");
def nulls: select(. == null);
def values: select(. != null);
def scalars: select(type | . != "array" and . != "object");

# Generators
def recurse(f): def r: ., (f | r); r;
def recurse(f; cond): def r: ., (f | select(cond) | r); r;
def recurse: ..;
def repeat(f): def r: f, r; r;
def while(cond; update): def r: if cond then ., (update | r) else empty end; r;
def until(cond; next): def r: if cond then . else (next | r) end; r;
def range($upto): _range(0; $upto);
def range($from; $upto): _range($from; $upto);
# What is no number is counted down like one, which is an error.
def limit($n; f): if $n | _gt(0) then
    if $n | type == "number" then _limit($n; f) else f | _value($n | _sub(1)) end
  elif $n | _eq(0) then empty
  else error("limit doesn't support negative count") end;
def skip($n; f): if $n | _gt(0) then
    if $n | type == "number" then _skip($n | floor; f) else f | _value($n | _sub(1)) end
  elif $n | _eq(0) then f
  else error("skip doesn't support negative count") end;
def nth($n; f): if $n | _lt(0) then error("nth doesn't support negative indices")
  else first(skip($n; f)) end;
def isempty(g): first((g | false), true);
def all(g; cond): isempty(g | cond and empty);
def any(g; cond): isempty(g | cond or empty) | not;
def all(cond): all(.[]; cond);
def any(cond): any(.[]; cond);
def all: all(.[]; .);
def any: any(.[]; .);
def IN(s): . as $x | any(s | _eq($x); .);
def IN(src; s): any(s as $x | src | _eq($x); .);

# Paths
def first: _index(0);
def last: _index(-1);
def nth($n): _index($n);
def index($i): indices($i) | _index(0);
def rindex($i): indices($i) | _index(-1);
def paths: _skip(1; path(..));
def paths(f): path(.. | select(f)) | select(length > 0);
def setpath(p; v): v as $v | p as $p | _setpath($p; $v);
def pick(f): . as $in | reduce path(f) as $p (null; _setpath($p; $in | getpath($p)));
def walk(f): def w: if type == "object" then _modify_items(w)
  elif type == "array" then [.[] | w] else . end | f; w;
def truncate_stream(stream): . as $n | null | stream | . as $in
  | if (_index(0) | length) > $n
    then _setpath([0]; $in | _index(0) | _index({"start": $n, "end": null}))
    else empty end;

# Arrays and objects
def with_entries(f): to_entries | [.[] | f] | from_entries;
def combinations: if length == 0 then [] else
  _index(0)[] as $x | (_index({"start": 1, "end": null}) | combinations) as $y | [$x] | _add($y) end;
def combinations(n): . as $dot | [range(n) | $dot] | combinations;
def in(xs): . as $x | xs | has($x);
def inside(xs): . as $x | xs | contains($x);
def INDEX(stream; f): reduce stream as $row ({}; _assign($row; _index($row | f | tostring)));
def INDEX(f): INDEX(.[]; f);
def JOIN($idx; f): [.[] | [., (f as $k | $idx | _index($k))]];
def JOIN($idx; stream; f): stream | [., (f as $k | $idx | _index($k))];
def JOIN($idx; stream; f; join): stream | [., (f as $k | $idx | _index($k))] | join;

# Texts
def trimstr($val): ltrimstr($val) | rtrimstr($val);
def match(re; flags): flags as $f | re as $re | _match($re; $f; "match");
def match($val): _match($val; "match");
def test(re; flags): flags as $f | re as $re | _match($re; $f; "test");
def test($val): _match($val; "test");
def capture(re; flags): flags as $f | re as $re | _match($re; $f; "capture");
def capture($val): _match($val; "capture");
def scan($re; $flags): _match($re; "g" | _add($flags); "scan");
def scan($re): scan($re; null);
def split($re; $flags): _split($re; $flags | _add("g"));
def splits($re; $flags): split($re; $flags)[];
def splits($re): splits($re; null);
def sub($re; s; $flags): _sub($re; $flags; s);
def sub($re; s): sub($re; s; "");
def gsub($re; s; flags): sub($re; s; flags | _add("g"));
def gsub($re; s): sub($re; s; "g");

# Times
def fromdateiso8601: strptime("%Y-%m-%dT%H:%M:%SZ") | mktime;
def todateiso8601: strftime("%Y-%m-%dT%H:%M:%SZ");
def fromdate: fromdateiso8601;
def todate: todateiso8601;
def localtime: if type == "number" then . as $t | _askable | _localtime | _restore($t)
  else error("localtime() requires numeric inputs") end;
def strflocaltime(f): f as $f
  | (if type == "number" then localtime else . end) as $time
  | (_askable | if . == null then "UTC +0000" else _zone("%Z %z") end) as $zone
  | $time | _strflocaltime($f; $zone);

# Numbers: of several arguments the last one is taken first
def atan2(a; b): b as $b | a as $a | _atan2($a; $b);
def copysign(a; b): b as $b | a as $a | _copysign($a; $b);
def drem(a; b): b as $b | a as $a | _remainder($a; $b);
def fdim(a; b): b as $b | a as $a | _fdim($a; $b);
def fma(a; b; c): c as $c | b as $b | a as $a | _fma($a; $b; $c);
def fmax(a; b): b as $b | a as $a | _fmax($a; $b);
def fmin(a; b): b as $b | a as $a | _fmin($a; $b);
def fmod(a; b): b as $b | a as $a | _fmod($a; $b);
def hypot(a; b): b as $b | a as $a | _hypot($a; $b);
def jn(a; b): b as $b | a as $a | _jn($a | trunc; $b);
def ldexp(a; b): b as $b | a as $a | _ldexp($a; $b);
def nextafter(a; b): b as $b | a as $a | _nextafter($a; $b);
def nexttoward(a; b): nextafter(a; b);
def pow(a; b): b as $b | a as $a | _pow($a; $b);
def remainder(a; b): drem(a; b);
def scalb(a; b): ldexp(a; b);
def scalbln(a; b): ldexp(a; b);
def yn(a; b): b as $b | a as $a | _yn($a | trunc; $b);
def gamma: tgamma;
def lgamma_r: [lgamma, _gamma_sign];

# The world outside
def debug(msgs): (msgs as $m | _value($m | debug) | empty), .;
def halt_error: halt_error(5);
