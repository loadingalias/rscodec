#!/usr/bin/env bash
# Fetches the test data that Git does not hold, and checks each file. README.md and benches/data/README.md give the sources.
set -euo pipefail
cd "$(dirname "$0")"

# fetch <checksum list> <URL of a directory> [pattern]: gets each file that the list names and the pattern selects.
fetch() {
  local list
  list=$(grep -- "${3:-}" "$1")
  sha256sum -c - <<< "$list" > /dev/null 2>&1 && return
  awk -v url="$2" '{ n = split($2, path, "/"); printf "url = \"%s/%s\"\noutput = \"%s\"\n", url, path[n], $2 }' <<< "$list" |
    curl -fsSLZ --retry 3 --parallel-max 8 --compressed --fail-early --create-dirs -K -
  sha256sum -c - <<< "$list"
}

github=https://raw.githubusercontent.com
unicode=https://www.unicode.org/Public/MAPPINGS
(
  cd ../../benches/data
  fetch corpora.sha256 $github/simdjson/simdjson-data/4197c425e857f0ec38e89822fdd0bd9ea21f4daf/jsonexamples
  fetch protobuf.sha256 $github/anthropics/buffa/1f5d80e2c8d31c147742d8ec826a3219c4fcd4a7/benchmarks/datasets
)
fetch numbers.sha256 $github/nigeltao/parse-number-fxx-test-data/55d79b184b7d8fac2e143e89dc19b766ec4e54b8/data
fetch brotli.sha256 $github/google/brotli/db24a98aed38a16de78cc05ca15cdd8dc2a0d92d/tests/testdata
for part in commons-compress dotnetzip go/compress go/crypto go/regexp lbzip2 pyflate; do
  fetch bzip2-tests.sha256 https://gitlab.com/bzip2/bzip2-testfiles/-/raw/35405e1f88802c5c0169c8a61a2ca2881897eecc/$part /$part/
done
fetch xz-utils.sha256 $github/tukaani-project/xz/4ff438ec456af147cd881dc2e168c7d555ef5b51/tests/files
fetch unicode.sha256 $unicode/ISO8859 /8859-
fetch unicode.sha256 $unicode/VENDORS/MICSFT/WINDOWS /CP
fetch xmlconf.sha256 https://www.w3.org/XML/Test
tar -xzf fetched/xmlts20130923.tar.gz -C fetched
