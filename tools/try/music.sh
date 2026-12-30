#!/bin/sh
# Makes a few test songs: tools/try/music.sh FOLDER
set -e
mkdir -p "$1/Music/Bløssom/Ünder (Glass)" "$1/Books/The Long Tide"
n=1
for f in 220 330 440; do
  ffmpeg -v error -y -f lavfi -i "sine=frequency=$f:duration=60:sample_rate=48000,tremolo=f=0.2:d=0.8" -sample_fmt s32 -metadata title="Söng $n" -metadata artist="Bløssom" -metadata album="Ünder (Glass)" -metadata track=$n "$1/Music/Bløssom/Ünder (Glass)/0$n Söng $n.flac"
  n=$((n + 1))
done
ffmpeg -v error -y -f lavfi -i "sine=frequency=200:duration=90" -metadata title="The Long Tide" -metadata artist="A. Reader" -metadata album="The Long Tide" -b:a 64k "$1/Books/The Long Tide/book.m4a"
