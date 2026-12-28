#!/bin/sh
# full.sh <tag>: build the worktree client, score it, list what changed against trunk's DIFFER set.
cd "$HOME/.t3-pc-sandbox/worktrees/OpenARK/t3-320d7226-02899ea9517aa82e/blood-ark-client" || exit 1
export ARK_DIR="C:/Program Files (x86)/Steam/steamapps/common/ARK (Stream)"
P=$HOME/.cache/oa-pass
blood build -o $P/client_$1.exe 2>&1 | tail -4 | grep -v "^ok" 
cd ..
OA_CACHE=$P/pvfresh OA_TAG=$1 OA_EXE=$P/client_$1.exe bun truth-pack/score.ts --probe-exe $P/keeplog.mjs --why "" > $P/score_$1.txt 2>&1
grep -a "client:" $P/score_$1.txt
grep -a ^DIFFER $P/score_cl.txt | sed 's/:.*//' | sort > $P/base.d
grep -a ^DIFFER $P/score_$1.txt | sed 's/:.*//' | sort > $P/new.d
echo "LOST:"; comm -13 $P/base.d $P/new.d
echo "GAINED:"; comm -23 $P/base.d $P/new.d
