#!/usr/bin/env bash
# Seed the ISOLATED glass-shots hub with FIXTURE data (fake names only).
# Usage: seed.sh <port> <data-root>   (refuses 3001 and ~/.permagent)
set -euo pipefail
PORT="${1:?port}"; ROOT="${2:?data root}"
[[ "$PORT" == "3001" ]] && { echo "refusing to seed :3001 (the owner's live hub)"; exit 2; }
[[ "$ROOT" == "$HOME/.permagent"* ]] && { echo "refusing to seed the real data root"; exit 2; }
DB="$ROOT/spectral/permagent.db"
TOK="$(python3 -c "import json;print(json.load(open('$ROOT/secrets/daemon_token.json'))['token'])")"
API="http://127.0.0.1:$PORT"
H=(-H "Authorization: Bearer $TOK" -H 'Content-Type: application/json')

if [[ "$(sqlite3 "$DB" "select count(*) from people where entity_uuid='person-fixture-0'")" != "0" ]]; then
  echo "already seeded"; exit 0
fi

mk() { curl -fsS -X POST "${H[@]}" -d "$1" "$API/api/projects" | python3 -c "import sys,json;print(json.load(sys.stdin)['id'])"; }
P1=$(mk '{"name":"Harbor Notes app","description":"Fixture: a note-taking app launch."}')
P2=$(mk '{"name":"Lantern Cafe site","description":"Fixture: marketing site for a neighbourhood cafe."}')
P3=$(mk '{"name":"Orchard Ledger","description":"Fixture: bookkeeping tool for a small orchard."}')

NOW="$(date -u +%Y-%m-%dT%H:%M:%S.000Z)"
ago() { local u="${1: -1}"; [[ "$u" == "h" ]] && u="H"; [[ "$u" == "m" ]] && u="M"; date -u -v-"${1%?}${u}" +%Y-%m-%dT%H:%M:%S.000Z; }

# Cards: 4-5 per project on the three default columns.
for P in "$P1" "$P2" "$P3"; do
  C=($(sqlite3 "$DB" "select id from board_columns where project_id='$P' order by position"))
  i=0
  for T in "Draft launch checklist" "Review onboarding copy" "Fix export formatting" "Collect beta feedback" "Plan the next release"; do
    col=${C[$((i % 3))]}
    sqlite3 "$DB" "insert into cards (id,project_id,card_type,title,description,column_id,position,created_by) values ('card-$P-$i','$P','standard','$T','Fixture card for the glass screenshot harness.','$col',$i,'user')"
    i=$((i+1))
  done
done

# People (fake).
declare -a PEOPLE=("Mira Okafor|Head of Design|Fernwood Studio|mira@example.test" "Tobias Lindqvist|Engineering Lead|Fernwood Studio|tobias@example.test" "Ana Beltran|Founder|Lantern Cafe|ana@example.test" "Kofi Mensah|Accountant|Orchard Ledger Co|kofi@example.test" "Priya Raman|Product Manager|Harbor Labs|priya@example.test" "Jonas Weber|Advisor|Independent|jonas@example.test")
n=0; PIDS=()
for rec in "${PEOPLE[@]}"; do
  IFS='|' read -r name role co email <<<"$rec"
  id="person-fixture-$n"; PIDS+=("$id")
  sqlite3 "$DB" "insert into people (entity_uuid,canonical_id,display_name,role,company,email,notes,last_contact_at) values ('$id','fixture-$n','$name','$role','$co','$email','Fixture contact.','$(ago ${n}d)')"
  n=$((n+1))
done
sqlite3 "$DB" "insert into project_people (project_id,entity_uuid,role) values ('$P1','${PIDS[0]}','Design'),('$P1','${PIDS[1]}','Engineering'),('$P1','${PIDS[4]}','Product'),('$P2','${PIDS[2]}','Owner'),('$P3','${PIDS[3]}','Finance')"

# Meetings.
n=0
for T in "Weekly product sync|1d" "Cafe site kickoff|3d" "Ledger review with Kofi|6d"; do
  IFS='|' read -r title back <<<"$T"; mid="meeting-fixture-$n"; proj=$P1; [[ $n == 1 ]] && proj=$P2; [[ $n == 2 ]] && proj=$P3
  s="$(ago $back)"
  sqlite3 "$DB" "insert into meetings (id,project_id,title,title_source,started_at,ended_at,source,sides,summary_markdown,transcript,created_at,updated_at) values ('$mid','$proj','$title','user','$s','$s','desktop','both','## Summary\n\n- Agreed the next milestone and owners.\n- Open question on pricing copy.\n\n## Action items\n\n- Mira to share the new mockups.\n- Tobias to confirm the export fix.','[]','$s','$s')"
  sqlite3 "$DB" "insert into meeting_attendees (id,meeting_id,entity_uuid,display_name,email,source,match_kind,confirmed,created_at) values ('att-$n-a','$mid','${PIDS[0]}','Mira Okafor','mira@example.test','manual','manual',1,'$s'),('att-$n-b','$mid','${PIDS[1]}','Tobias Lindqvist','tobias@example.test','manual','manual',1,'$s')"
  n=$((n+1))
done

# Chat sessions with a short fake conversation.
n=0
for T in "Plan the launch week|2h" "Summarise the beta feedback|1d" "Draft cafe opening hours copy|2d"; do
  IFS='|' read -r name back <<<"$T"; sid="fixture-session-$n"; t="$(ago $back)"
  sqlite3 "$DB" "insert into sessions (id,name,description,user_set_name,session_type,working_dir,created_at,updated_at,accumulated_cost_usd) values ('$sid','$name','',1,'user','$ROOT','$t','$t',0.04)"
  sqlite3 "$DB" "insert into messages (session_id,message_id,role,content_json,created_timestamp,created_at) values ('$sid','m-$n-1','user','[{\"type\":\"text\",\"text\":\"Can you help me with: $name?\"}]',$(date +%s),'$t'),('$sid','m-$n-2','assistant','[{\"type\":\"text\",\"text\":\"Of course. Here is a first pass.\\n\\n1. Confirm the goal and the owner\\n2. List what is blocking it\\n3. Pick the smallest next step\\n\\nWant me to turn this into cards on the board?\"}]',$(date +%s),'$t')"
  n=$((n+1))
done
# --- Lane A fixtures: goals with workers, pending decisions, recent agent sessions.
# State-bound goal columns (Home's active goals read `state_binding`).
sqlite3 "$DB" "update board_columns set column_kind='state', state_binding='in_progress' where project_id='$P1' and name='Doing'; update board_columns set column_kind='state', state_binding='ready' where project_id='$P2' and name='Backlog'; update board_columns set column_kind='state', state_binding='complete' where project_id='$P1' and name='Done'"
col() { sqlite3 "$DB" "select id from board_columns where project_id='$1' and name='$2'"; }
goal() { # id project column title worker note
  sqlite3 "$DB" "insert into cards (id,project_id,card_type,title,description,column_id,position,created_by,assigned_to,metadata_json) values ('$1','$2','goal','$4','Fixture goal.','$3',20,'henry','$5','{}')"
}
goal goal-fx-1 "$P1" "$(col "$P1" Doing)" "Ship the offline mode for Harbor Notes" claude-code
goal goal-fx-2 "$P1" "$(col "$P1" Doing)" "Tighten the onboarding copy" codex
goal goal-fx-3 "$P2" "$(col "$P2" Backlog)" "Draft the opening-week menu page" hermes
dec() { # id kind goal project tier headline detail hours
  sqlite3 "$DB" "insert into decisions (id,kind,goal_id,project_id,tier,headline,detail,payload_json,rank,status,created_at) values ('$1','$2',$3,'$4',2,'$5','$6','{}',$8,'open','$(ago $7)')"
}
dec dec-fx-1 approve_review "'goal-fx-1'" "$P1" "Offline mode is ready for your review" "Fixture: the worker finished the change and ran the checks." 3h 3
dec dec-fx-2 choice "'goal-fx-3'" "$P2" "Pick a tone for the cafe menu page" "Fixture: two drafts are ready." 1h 2
dec dec-fx-3 risk_gate "NULL" "$P3" "Allow the ledger export to write to Documents" "Fixture: wants to save a CSV." 20m 1
# Recent agent sessions inside the digest window (finished lately).
n=10
for T in "Weekly competitor scan|1h" "Reconcile March receipts|3h" "Summarise the beta feedback thread|5h"; do
  IFS='|' read -r name back <<<"$T"; sid="fixture-session-$n"; t="$(ago $back)"
  sqlite3 "$DB" "insert into sessions (id,name,description,user_set_name,session_type,working_dir,created_at,updated_at,accumulated_cost_usd) values ('$sid','$name','',1,'user','$ROOT','$t','$t',0.31)"
  n=$((n+1))
done
echo "seeded: 3 projects, 15 cards, ${#PEOPLE[@]} people, 3 meetings, 3 chats"
