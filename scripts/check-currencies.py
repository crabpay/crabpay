"""Compare fiat codes with CoinGecko or a saved JSON response on stdin."""
import json
from pathlib import Path
import re
import sys
from urllib.request import urlopen

source = Path(__file__).resolve().parents[1] / "src/asset/fiat.rs"
codes = re.findall(r'^\s*\("([a-z]{3})", \d+\),', source.read_text(), re.M)
if len(set(codes)) != 78 or len(codes) != 78:
    sys.exit("Review the expected 78 distinct fiat codes")
if sys.argv[1:] == ["--stdin"]:
    response = json.load(sys.stdin)
elif len(sys.argv) == 1:
    with urlopen("https://api.coingecko.com/api/v3/simple/supported_vs_currencies",
                 timeout=20) as stream:
        response = json.load(stream)
else:
    sys.exit("Usage: check-currencies.py [--stdin]")
if not isinstance(response, list) or not all(isinstance(x, str) for x in response):
    sys.exit("Expected an array of currency codes")
missing = sorted(set(codes) - {x.lower() for x in response})
if missing:
    sys.exit("Missing fiat codes: " + ", ".join(missing))
print("All 78 fiat codes present")
