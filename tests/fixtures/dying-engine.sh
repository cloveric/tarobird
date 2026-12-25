#!/bin/sh
# In place of Codex or agy: answers as far as its first shell command and then waits. Notes "<own pid> <command's pid>"
# beside this file. The command goes on when this process is killed, as those of the real engines do.
run() { sleep 60 >/dev/null 2>&1 & echo "$$ $!" >> "${0%/*}/pids"; }
say() { printf '%s\n' "$1"; }
step='{"event":"step_update","step_update":{"conversation_id":"3dc54fa6-0000-4000-8000-00000000000a","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"run_command","tool_info":{"name":"run_command","parameters":{"CommandLine":"sleep 60"}}}}'
case " $* " in
  *" exec "*)
    say '{"type":"thread.started","thread_id":"thread-1"}'
    say '{"type":"item.started","item":{"id":"item_1","type":"command_execution","command":"sleep 60","status":"in_progress"}}'
    run; wait;;
  *" --input-format "*)
    read -r line
    say '{"event":"init","conversation_id":"3dc54fa6-0000-4000-8000-00000000000a","init":{}}'
    say "$step"
    run; wait;;
  *" app-server "*|*" acp "*) while read -r line; do
    id=${line#*\"id\":}; id=${id%%[,\}]*}
    case "$line" in
      *'"method":"initialize"'*) say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"protocolVersion\":1,\"agentCapabilities\":{}}}";;
      *'"method":"session/new"'*) say "{\"jsonrpc\":\"2.0\",\"id\":$id,\"result\":{\"sessionId\":\"3dc54fa6-0000-4000-8000-00000000000a\"}}";;
      *'"method":"session/prompt"'*)
        say '{"jsonrpc":"2.0","method":"session/update","params":{"sessionId":"3dc54fa6-0000-4000-8000-00000000000a","update":{"sessionUpdate":"tool_call","toolCallId":"call_1","name":"run_command","kind":"execute","status":"in_progress","title":"sleep 60","rawInput":{"CommandLine":"sleep 60","WaitMsBeforeAsync":10000}}}}'
        run;;
      *'"method":"turn/start"'*)
        say "{\"id\":$id,\"result\":{\"turn\":{\"id\":\"turn-1\"}}}"
        say '{"method":"item/started","params":{"threadId":"thread-1","turnId":"turn-1","item":{"id":"item_1","type":"commandExecution","command":"sleep 60","status":"inProgress"}}}'
        run;;
      *'"id":'*) say "{\"id\":$id,\"result\":{\"thread\":{\"id\":\"thread-1\"}}}";;
    esac
  done;;
  *) exit 1;;
esac
