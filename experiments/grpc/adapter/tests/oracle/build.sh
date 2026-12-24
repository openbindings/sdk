#!/bin/sh
# Builds the C++ oracle into $1 with the protobuf that ships protoc 33.4 (Homebrew).
P=${PREFIX:-/opt/homebrew}
exec clang++ -std=c++17 -I"$P/include" "$(dirname "$0")/oracle.cc" -L"$P/lib" -lprotobuf \
  $(ls "$P"/lib/libabsl_{status,strings,cord,log_internal_message,log_internal_check_op}*.dylib | grep -v '\.[0-9]') -o "$1"
