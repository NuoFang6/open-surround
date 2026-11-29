#!/usr/bin/env bash
# verify-combinata.sh — verifica sul nodo vero della scelta delle uscite (doc 12.18, passo L2,
# criteri 1-3). Tutto su null sink privati (os-verify-null-a, -b, -c): mai udibile.
#
#   uguale     criterio 1 e 2, per un caso dei giochi (gaming-performance/canali71) e uno delle
#              applicazioni (custom2-default/stereo-app), con i blob catturati:
#                auto       --target null-a, come fino alla 0.3.0: registrazione di riferimento,
#                           confrontata anche con la loopback.wav di Windows (residuo <= −130 dB)
#                uno        `uscita null-b` dal socket: nel grafo niente sink combinato, l'uscita
#                           va dritta a null-b, registrazione bit-identica al riferimento
#                combinata  `uscita null-a null-b`, con la sincronia accesa e spenta: le due
#                           registrazioni bit-identiche al riferimento
#   impostazioni  la scelta salvata nel file delle impostazioni (--settings): un dispositivo
#              (destinazione nelle proprietà del flusso) e due (sink combinato all'avvio);
#              bit-identiche alla stessa riproduzione senza scelta; `stato` dice uscita=1 e 2
#   latenza    criterio 1: latenza misurata con os-pw-latency e latenza annunciata dal nodo
#              uguali in automatica, con un dispositivo e dopo un giro automatica → combinata →
#              un dispositivo → automatica; in combinata solo misurata, per confronto
#   cambi      criterio 3: durante una riproduzione di 66 s, automatica → uno → due → sincronia
#              spenta → tre con un membro assente, che poi compare e sparisce → tre cambi di fila
#              senza pause (il registro arriva dopo i comandi) → uno → automatica.
#              A ogni passo il grafo atteso (sink combinato, flussi dei membri, destinazione
#              dell'uscita); alla fine, con la riproduzione ancora in corso, nessun errore,
#              nessuna fine di sessione, il modulo Dolby mai riconfigurato e l'uscita sempre al
#              suo posto
#
# Il nodo parte con --no-fallback: se la sua destinazione mancasse anche per un attimo,
# WirePlumber toglierebbe l'uscita invece di mandarla su un dispositivo vero, e la prova
# fallisce. Uscite in target/verify-combinata. Servono target/verify (ln -s ../private/verify
# target/verify) e i segnali preparati da verify-pipewire.sh.
#
# Uso:
#   docs/reference/verify-combinata.sh [uguale|impostazioni|latenza|cambi|tutto] [DLL]

set -u
cd "$(dirname "$0")/../.."

WHAT="${1:-tutto}"
DLL="${2:-$HOME/.local/share/open-surround/DolbyAudioProcessing.dll}"
VERIFY=target/verify
SIG=target/verify-pipewire/signals
OUT=target/verify-combinata
NODE=target/debug/os-pipewire
OSCTL=target/debug/os-ctl
LATENCY=target/debug/os-pw-latency
WAVCMP=target/debug/wavcmp
PREFIX=os-verify
NA=$PREFIX-null-a
NB=$PREFIX-null-b
NC=$PREFIX-null-c
SOCK="${XDG_RUNTIME_DIR:-/dev/shm}/os-verify-combinata.sock"
RECDIR="${XDG_RUNTIME_DIR:-/dev/shm}/os-verify-combinata"
GAMES=gaming-performance/canali71
APPS=custom2-default/stereo-app

for tool in pw-play pw-record pw-cli pw-dump wpctl ffmpeg python3; do
    command -v "$tool" > /dev/null || { echo "manca $tool"; exit 1; }
done
[ -x "$NODE" ] && [ -x "$OSCTL" ] && [ -x "$LATENCY" ] && [ -x "$WAVCMP" ] || { echo "prima: cargo build"; exit 1; }
[ -d "$VERIFY/$GAMES" ] && [ -d "$VERIFY/$APPS" ] || { echo "manca $VERIFY (ln -s ../private/verify target/verify)"; exit 1; }
[ -f "$SIG/canali71.wav" ] && [ -f "$SIG/stereo.wav" ] || { echo "prima: verify-pipewire.sh (segnali preparati)"; exit 1; }
mkdir -p "$OUT" "$RECDIR"

node_id() {
    pw-dump 2>/dev/null | python3 -c '
import json, sys
for o in json.load(sys.stdin):
    if o.get("type", "").endswith(":Node") and o["info"]["props"].get("node.name") == sys.argv[1]:
        print(o["id"]); break' "$1"
}

wait_node() {
    for _ in $(seq 50); do
        id=$(node_id "$1")
        [ -n "$id" ] && { echo "$id"; return 0; }
        sleep 0.2
    done
    return 1
}

stop() {
    kill -INT "$1" 2> /dev/null || return 0
    for _ in $(seq 100); do
        kill -0 "$1" 2> /dev/null || { wait "$1" 2> /dev/null; return 0; }
        sleep 0.1
    done
    kill -KILL "$1" 2> /dev/null; wait "$1" 2> /dev/null
}

# Stato del grafo in una riga: "combinata=<nodi> flussi=<membri> uscita=<destinazioni>", con i
# membri (null sink dei flussi del sink combinato) e le destinazioni (sink in cui entra l'uscita del
# nodo) in ordine e separati da virgole.
graph() {
    pw-dump 2>/dev/null | python3 -c '
import json, sys
p = sys.argv[1]
objs = json.load(sys.stdin)
nodes = {o["id"]: o["info"]["props"] for o in objs if o.get("type", "").endswith(":Node")}
comb = [i for i, q in nodes.items() if q.get("node.name") == p + "-combinata"]
members = sorted(str(q.get("target.object")) for q in nodes.values() if str(q.get("node.name", "")).startswith("output." + p + "-combinata"))
out = [i for i, q in nodes.items() if q.get("node.name") == p + "-output"]
dest = set()
for o in objs:
    if o.get("type", "").endswith(":Link"):
        i = o["info"]
        n = nodes.get(i["input-node-id"], {}).get("node.name", "?")
        if i["output-node-id"] in out and n.startswith(p):
            dest.add(n)
print("combinata=%d flussi=%s uscita=%s" % (len(comb), ",".join(members) or "-", ",".join(sorted(dest)) or "-") + ("" if out else " (uscita assente)"))' "$PREFIX"
}

# Aspetta (fino a 5 s) che il grafo sia "$1"; in $GOT lo stato visto.
expect() {
    for _ in $(seq 25); do
        GOT=$(graph)
        [ "$GOT" = "$1" ] && return 0
        sleep 0.2
    done
    return 1
}

pass=0
fail=0
verdict() { # descrizione, esito (0 = OK), dettagli
    if [ "$2" -eq 0 ]; then
        echo "OK    $1${3:+: $3}"
        pass=$((pass + 1))
    else
        echo "FAIL  $1${3:+: $3}"
        fail=$((fail + 1))
    fi
}

ctl() {
    "$OSCTL" --socket "$SOCK" "$@" >> "$out/os-ctl.txt" 2>&1
}

# Righe "canale N: … BIT-IDENTICO" di wavcmp (2 = stereo identico).
bit() {
    "$WAVCMP" --onset "$1" "$2" > "$3" 2>&1
    grep -c 'BIT-IDENTICO' "$3"
}

worst() {
    grep -E '^canale' "$1" | grep -oP 'guadagno stimato [-+]?[0-9.]+ dB, residuo \K-?[0-9.]+(?= dB rel\.)' | sort -g | tail -1
}

errors() {
    grep '^\[nodo\]' "$1" | tail -1 | grep -oP 'errori \K[0-9]+'
}

null_sink() {
    pw-cli create-node adapter "{ factory.name=support.null-audio-sink node.name=$1 \
        node.description=\"open-surround verifica ($1)\" media.class=Audio/Sink \
        audio.position=[FL FR] audio.rate=48000 object.linger=true }" > /dev/null
    wpctl set-volume "$(wait_node "$1")" 1.0
}

destroy() {
    id=$(node_id "$1")
    [ -n "$id" ] && pw-cli destroy "$id" > /dev/null 2>&1
}

node_pid=""
recs=()
player=""
cleanup() {
    [ -n "$player" ] && stop "$player"
    for r in "${recs[@]}"; do stop "$r"; done
    [ -n "$node_pid" ] && stop "$node_pid"
    for n in "$NA" "$NB" "$NC"; do destroy "$n"; done
    rm -rf "$RECDIR" "$SOCK"
}
trap cleanup EXIT

# Avvia il nodo: argomenti in più dopo i fissi. Volume dei sink al 100%.
start_node() {
    out_log="$1"
    shift
    "$NODE" --dll "$DLL" --name "$PREFIX" --no-fallback --socket "$SOCK" -v "$@" > "$out_log" 2>&1 &
    node_pid=$!
    local n id
    for n in "$PREFIX-7.1" "$PREFIX-stereo" "$PREFIX-output"; do
        id=$(wait_node "$n") || { echo "il nodo non è partito (vedi $out_log)"; tail -5 "$out_log"; return 1; }
        [ "$n" != "$PREFIX-output" ] && wpctl set-volume "$id" 1.0
    done
    for _ in $(seq 25); do [ -S "$SOCK" ] && return 0; sleep 0.2; done
    return 1
}

stop_node() {
    stop "$node_pid"
    node_pid=""
}

# Registra i monitor dei null sink dati (in $RECDIR/<nome>.wav) mentre suona $1 nel sink $2.
play_recorded() {
    local input="$1" sink="$2"
    shift 2
    recs=()
    for n in "$@"; do
        rm -f "$RECDIR/$n.wav"
        pw-record --target "$n" -P '{ stream.capture.sink = true }' --format f32 --rate 48000 \
            --channels 2 "$RECDIR/$n.wav" > /dev/null 2>&1 &
        recs+=($!)
    done
    sleep 1
    pw-play --target "$sink" -P '{ channelmix.upmix = false }' --volume 1.0 "$input" > /dev/null 2>&1
    sleep 1
    for r in "${recs[@]}"; do stop "$r"; done
    recs=()
}

case_args() { # cartella del caso → "segnale sink volume"
    local dir="$VERIFY/$1" info vol sig sink
    info=$(cat "$dir/info.txt")
    vol=$(grep -oP 'volume \K-?[0-9.]+(?= dB)' <<<"$info" | head -1)
    sig=$(grep -oP '^ingresso: \K.+?(?= \([0-9]+ canali)' <<<"$info" | head -1)
    sig="${sig##*[/\\]}"
    sink="$PREFIX-7.1"
    grep -q "stream WASAPI" <<<"$info" && sink="$PREFIX-stereo"
    echo "$SIG/$sig $sink $vol"
}

for n in "$NA" "$NB"; do
    destroy "$n"
    null_sink "$n"
done
destroy "$NC"

# ---------------------------------------------------------------------------------------------
if [ "$WHAT" = uguale ] || [ "$WHAT" = tutto ]; then
    for c in "$GAMES" "$APPS"; do
        read -r input sink vol <<<"$(case_args "$c")"
        name=$(tr / - <<<"$c")
        for mode in auto uno combinata combinata-senza-sincronia; do
            out="$OUT/uguale/$name/$mode"
            mkdir -p "$out"
            rm -f "$out/os-ctl.txt"
            start_node "$out/node.log" --capture "$VERIFY/$c" --volume-db "$vol" --target "$NA" || { verdict "$name $mode" 1 "il nodo non è partito"; continue; }
            case $mode in
                auto) want="combinata=0 flussi=- uscita=$NA"; recorded=("$NA") ;;
                uno) ctl uscita "$NB"; want="combinata=0 flussi=- uscita=$NB"; recorded=("$NB") ;;
                combinata) ctl uscita "$NA" "$NB"; want="combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata"; recorded=("$NA" "$NB") ;;
                *) ctl sincronia off; ctl uscita "$NA" "$NB"; want="combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata"; recorded=("$NA" "$NB") ;;
            esac
            expect "$want"
            shape=$?
            graph_seen="$GOT"
            play_recorded "$input" "$sink" "${recorded[@]}"
            after=$(graph)
            stop_node
            e=$(errors "$out/node.log")
            detail="grafo «$graph_seen»"
            ok=$shape
            [ "$after" = "$want" ] || { ok=1; detail="$detail, dopo «$after»"; }
            [ "${e:-1}" = 0 ] || { ok=1; detail="$detail, errori ${e:-?}"; }
            if [ "$mode" = auto ]; then
                mv "$RECDIR/$NA.wav" "$out/riferimento.wav"
                "$WAVCMP" --onset --segments 3 "$VERIFY/$c/loopback.wav" "$out/riferimento.wav" > "$out/wavcmp-windows.txt" 2>&1
                w=$(worst "$out/wavcmp-windows.txt")
                awk -v w="${w:-0}" 'BEGIN{exit (w+0 <= -130) ? 0 : 1}' || ok=1
                ref="$out/riferimento.wav"
                verdict "$name auto" "$ok" "$detail, contro Windows residuo ${w:-?} dB"
            else
                for n in "${recorded[@]}"; do
                    mv "$RECDIR/$n.wav" "$out/$n.wav"
                    b=$(bit "$ref" "$out/$n.wav" "$out/wavcmp-$n.txt")
                    [ "$b" = 2 ] || ok=1
                    detail="$detail, $n $([ "$b" = 2 ] && echo bit-identico || echo "diverso (residuo $(worst "$out/wavcmp-$n.txt") dB)")"
                done
                verdict "$name $mode" "$ok" "$detail"
            fi
            grep -q -- '-output: errore' "$out/node.log" && verdict "$name $mode: uscita del nodo" 1 "$(grep -m1 -- '-output: errore' "$out/node.log")"
        done
    done
fi

# ---------------------------------------------------------------------------------------------
if [ "$WHAT" = impostazioni ] || [ "$WHAT" = tutto ]; then
    out="$OUT/impostazioni"
    mkdir -p "$out"
    rm -f "$out/os-ctl.txt"
    input="$SIG/canali71.wav"
    # Il file della 0.3.0 con i profili di fabbrica (dai test di os-profiles), poi con le uscite.
    python3 - "$out" "$NA" "$NB" <<'EOF'
import json, sys
out, a, b = sys.argv[1:]
base = json.load(open("crates/os-profiles/tests/fixtures/settings-0.3.0-default.json"))
json.dump(base, open(f"{out}/nessuna.json", "w"))
json.dump(dict(base, outputs=[{"name": b, "description": "B"}]), open(f"{out}/una.json", "w"))
json.dump(dict(base, outputs=[{"name": a, "description": "A"}, {"name": b, "description": "B"}]), open(f"{out}/due.json", "w"))
EOF
    for f in nessuna una due; do
        if ! start_node "$out/node-$f.log" --settings "$out/$f.json" $([ "$f" = una ] || echo --target "$NB"); then
            verdict "impostazioni $f" 1 "il nodo non è partito (vedi $out/node-$f.log)"
            continue
        fi
        case $f in
            nessuna) want="combinata=0 flussi=- uscita=$NB"; state=auto ;;
            una) want="combinata=0 flussi=- uscita=$NB"; state=1 ;;
            due) want="combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata"; state=2 ;;
        esac
        expect "$want"
        ok=$?
        detail="grafo «$GOT»"
        s=$("$OSCTL" --socket "$SOCK" stato 2>&1)
        echo "$f: $s" >> "$out/os-ctl.txt"
        grep -q " uscita=$state " <<<"$s" || { ok=1; detail="$detail, stato senza uscita=$state"; }
        play_recorded "$input" "$PREFIX-7.1" "$NB"
        stop_node
        mv "$RECDIR/$NB.wav" "$out/$f.wav"
        e=$(errors "$out/node-$f.log")
        [ "${e:-1}" = 0 ] || { ok=1; detail="$detail, errori ${e:-?}"; }
        if [ "$f" != nessuna ]; then
            b=$(bit "$out/nessuna.wav" "$out/$f.wav" "$out/wavcmp-$f.txt")
            [ "$b" = 2 ] || ok=1
            detail="$detail, $([ "$b" = 2 ] && echo "bit-identica a nessuna scelta" || echo "diversa da nessuna scelta (residuo $(worst "$out/wavcmp-$f.txt") dB)")"
        fi
        verdict "impostazioni $f" "$ok" "$detail"
    done
fi

# ---------------------------------------------------------------------------------------------
if [ "$WHAT" = latenza ] || [ "$WHAT" = tutto ]; then
    out="$OUT/latenza"
    mkdir -p "$out"
    rm -f "$out/os-ctl.txt" "$out/misure.txt"
    if start_node "$out/node.log" --capture "$VERIFY/$GAMES" --target "$NA"; then
        measure() { # descrizione, monitor
            "$LATENCY" --sink "$PREFIX-7.1" --monitor "$2" --channels 8 > "$out/latenza-$1.txt" 2>&1
            m=$(grep -oP 'latenza nel grafo \K[0-9]+' "$out/latenza-$1.txt" | tail -1)
            echo "$1 $m" >> "$out/misure.txt"
            echo "$m"
        }
        expect "combinata=0 flussi=- uscita=$NA"
        l_auto=$(measure auto "$NA")
        ctl uscita "$NB"; expect "combinata=0 flussi=- uscita=$NB"
        l_uno=$(measure uno "$NB")
        ctl uscita "$NA" "$NB"; expect "combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata"
        l_comb=$(measure combinata "$NA")
        ctl uscita "$NB"; expect "combinata=0 flussi=- uscita=$NB"
        g_uno2="$GOT"
        l_uno2=$(measure uno-dopo-combinata "$NB")
        ctl uscita auto; expect "combinata=0 flussi=- uscita=$NA"
        g_auto2="$GOT"
        l_auto2=$(measure auto-dopo-combinata "$NA")
        stop_node
        announced=$(grep -oP 'annunciata al grafo con il modulo: \K[0-9]+' "$out/node.log" | sort -u | tr '\n' ' ')
        ok=0
        [ -n "$l_auto" ] && [ "$l_auto" = "$l_uno" ] && [ "$l_auto" = "$l_uno2" ] && [ "$l_auto" = "$l_auto2" ] || ok=1
        [ "$(wc -w <<<"$announced")" = 1 ] || ok=1
        [ "$g_uno2" = "combinata=0 flussi=- uscita=$NB" ] && [ "$g_auto2" = "combinata=0 flussi=- uscita=$NA" ] || ok=1
        verdict "latenza" "$ok" "misurata auto ${l_auto:-?}, uno ${l_uno:-?}, dopo la combinata uno ${l_uno2:-?} e auto ${l_auto2:-?} frame (in combinata ${l_comb:-?}); annunciata: ${announced:-?}frame"
    else
        verdict "latenza" 1 "il nodo non è partito"
    fi
fi

# ---------------------------------------------------------------------------------------------
if [ "$WHAT" = cambi ] || [ "$WHAT" = tutto ]; then
    out="$OUT/cambi"
    mkdir -p "$out"
    rm -f "$out/os-ctl.txt" "$out/passi.txt"
    long="$OUT/lungo71.wav"
    [ -f "$long" ] || ffmpeg -loglevel error -y -stream_loop 5 -i "$SIG/canali71.wav" -c:a pcm_f32le "$long"
    if start_node "$out/node.log" --capture "$VERIFY/$GAMES" --target "$NA"; then
        recs=()
        for n in "$NA" "$NB"; do
            pw-record --target "$n" -P '{ stream.capture.sink = true }' --format f32 --rate 48000 \
                --channels 2 "$RECDIR/$n.wav" > /dev/null 2>&1 &
            recs+=($!)
        done
        sleep 1
        pw-play --target "$PREFIX-7.1" -P '{ channelmix.upmix = false }' --volume 1.0 "$long" > /dev/null 2>&1 &
        player=$!
        sleep 2
        before=$(grep '^\[nodo\]' "$out/node.log" | tail -1)
        steps_ok=0
        step() { # descrizione, grafo atteso, comando os-ctl o azione
            local desc="$1" want="$2"
            shift 2
            "$@" >> "$out/os-ctl.txt" 2>&1 || { echo "$desc: comando fallito" >> "$out/passi.txt"; steps_ok=1; }
            if expect "$want"; then
                echo "OK    $desc: $GOT" >> "$out/passi.txt"
            else
                echo "FAIL  $desc: $GOT (atteso $want)" >> "$out/passi.txt"
                steps_ok=1
            fi
            sleep 1.5
        }
        c="$OSCTL --socket $SOCK"
        step "uno, uguale a --target" "combinata=0 flussi=- uscita=$NA" $c uscita "$NA"
        step "uno, l'altro" "combinata=0 flussi=- uscita=$NB" $c uscita "$NB"
        step "due" "combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata" $c uscita "$NA" "$NB"
        step "sincronia spenta" "combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata" $c sincronia off
        step "tre, uno assente" "combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata" $c uscita "$NA" "$NB" "$NC"
        step "il membro assente compare" "combinata=1 flussi=$NA,$NB,$NC uscita=$PREFIX-combinata" null_sink "$NC"
        step "il membro sparisce" "combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata" destroy "$NC"
        rapid() { $c sincronia on && $c uscita "$NA" "$NB" "$NC" && $c uscita "$NA" "$NB"; }
        step "tre cambi di fila" "combinata=1 flussi=$NA,$NB uscita=$PREFIX-combinata" rapid
        step "uno" "combinata=0 flussi=- uscita=$NB" $c uscita "$NB"
        step "automatica" "combinata=0 flussi=- uscita=$NA" $c uscita auto
        # Prima della fine della riproduzione, che chiude la sessione e riconfigura il modulo.
        sleep 1.2
        s=$($c stato 2>&1)
        after=$(grep '^\[nodo\]' "$out/node.log" | tail -1)
        playing=0
        kill -0 "$player" 2> /dev/null || playing=1
        stop "$player"
        player=""
        for r in "${recs[@]}"; do stop "$r"; done
        recs=()
        stop_node
        cat "$out/passi.txt"
        r0=$(grep -oP 'riconfigurazioni \K[0-9]+' <<<"$before")
        r1=$(grep -oP 'riconfigurazioni \K[0-9]+' <<<"$after")
        e=$(grep -oP 'errori \K[0-9]+' <<<"$after")
        ends=$(grep -oP 'fini-sessione=\K[0-9]+' <<<"$s")
        out_err=$(grep -c -- '-output: errore' "$out/node.log")
        ok=$steps_ok
        [ "$playing" = 0 ] || { ok=1; echo "      la riproduzione era già finita: allungare $long"; }
        [ -n "$r0" ] && [ "$r0" = "$r1" ] && [ "${e:-1}" = 0 ] && [ "${ends:-1}" = 0 ] && [ "$out_err" = 0 ] || ok=1
        pmax=$(grep -oP 'process max \K[0-9.]+' "$out/node.log" | sort -g | tail -1)
        verdict "cambi a caldo" "$ok" "riconfigurazioni del modulo ${r0:-?} → ${r1:-?}, errori ${e:-?}, fini di sessione ${ends:-?}, errori dell'uscita $out_err; process max ${pmax:-?} ms"
    else
        verdict "cambi a caldo" 1 "il nodo non è partito"
    fi
fi

echo
echo "passati: $pass   falliti: $fail"
[ "$fail" -eq 0 ] && [ "$pass" -gt 0 ]
