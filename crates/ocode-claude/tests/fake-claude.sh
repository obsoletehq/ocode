#!/bin/sh
# Stand-in for the `claude` binary. Tests link it into an empty directory, where the file
# `scenario` picks the behaviour; arguments, input and environment are recorded next to it.
dir=$(dirname "$0")
scenario=$(cat "$dir/scenario")
echo "$*" >>"$dir/args"
env >"$dir/env"

case "$1 $2" in
"--version ") echo "2.1.355 (Claude Code)"; exit 0 ;;
"auth status")
    if [ "$scenario" = logged_out ]; then
        echo '{"loggedIn": false, "authMethod": "none", "apiProvider": "firstParty"}'
        exit 1
    fi
    echo '{"loggedIn": true, "authMethod": "claude.ai", "subscriptionType": "pro", "email": "user@example.test"}'
    exit 0 ;;
"auth login") exit 0 ;;
esac

say() { printf '%s\n' "$1"; }

read_line() {
    IFS= read -r line || exit 0
    printf '%s\n' "$line" >>"$dir/input"
}

field() { printf '%s' "$line" | sed -n "s/.*\"$1\":\"\([^\"]*\)\".*/\1/p"; }

reply() { say "{\"type\":\"control_response\",\"response\":{\"subtype\":\"success\",\"request_id\":\"$1\",\"response\":{}}}"; }

# Reads up to the next user message, acknowledging mode changes on the way.
next_user() {
    while :; do
        read_line
        case "$line" in
        *'"type":"user"'*) uuid=$(field uuid); return ;;
        *set_permission_mode*) reply "$(field request_id)" ;;
        esac
    done
}

replay() { say "{\"type\":\"user\",\"isReplay\":true,\"uuid\":\"$uuid\",\"parent_tool_use_id\":null,\"message\":{\"role\":\"user\",\"content\":[]}}"; }
init() { say '{"type":"system","subtype":"init","session_id":"session-1"}'; replay; }

stream() { say "{\"type\":\"stream_event\",\"parent_tool_use_id\":null,\"event\":$1}"; }
text() {
    stream '{"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}'
    stream "{\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"text_delta\",\"text\":\"$1\"}}"
    stream '{"type":"content_block_stop","index":1}'
}
call_usage() { stream '{"type":"message_delta","delta":{},"usage":{"input_tokens":2,"output_tokens":7,"cache_read_input_tokens":100,"cache_creation_input_tokens":50}}'; }
tool_use() {
    say "{\"type\":\"assistant\",\"parent_tool_use_id\":null,\"message\":{\"content\":[{\"type\":\"tool_use\",\"id\":\"$1\",\"name\":\"$2\",\"input\":$3}]}}"
}
tool_result() {
    say "{\"type\":\"user\",\"parent_tool_use_id\":null,\"message\":{\"content\":[{\"type\":\"tool_result\",\"tool_use_id\":\"$1\",\"content\":\"$2\",\"is_error\":$3}]}}"
}
ask() {
    say "{\"type\":\"control_request\",\"request_id\":\"$1\",\"request\":{\"subtype\":\"can_use_tool\",\"tool_name\":\"$2\",\"input\":{\"command\":\"touch a\"},\"description\":\"Create a\",\"tool_use_id\":\"toolu_1\",\"permission_suggestions\":[{\"type\":\"addRules\",\"rules\":[{\"toolName\":\"Bash\",\"ruleContent\":\"touch a\"}],\"behavior\":\"allow\",\"destination\":\"localSettings\"},{\"type\":\"setMode\",\"mode\":\"acceptEdits\",\"destination\":\"session\"}]}}"
}
done_turn() {
    say '{"type":"result","subtype":"success","is_error":false,"result":"done","session_id":"session-1","usage":{"input_tokens":4,"output_tokens":20,"cache_read_input_tokens":200,"cache_creation_input_tokens":60}}'
}

if [ "$scenario" = unknown_session ]; then
    say '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["No conversation found with session ID: nope"]}'
    exit 1
fi

read_line
say '{"type":"system","subtype":"hook_started"}'
reply "$(field request_id)"

turns=0
while :; do
    next_user
    turns=$((turns + 1))
    case "$scenario" in
    text)
        init
        say 'this line is not json'
        say '{"type":"something_new","payload":1}'
        stream '{"type":"content_block_start","index":0,"content_block":{"type":"thinking"}}'
        stream '{"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"hmm"}}'
        sleep 0.05
        stream '{"type":"content_block_stop","index":0}'
        say '{"type":"stream_event","parent_tool_use_id":"toolu_9","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"subagent chatter"}}}'
        say '{"type":"assistant","parent_tool_use_id":"toolu_9","message":{"content":[{"type":"tool_use","id":"toolu_sub","name":"Read","input":{}}]}}'
        text 'turn '"$turns"
        tool_use toolu_1 Bash '{"command":"ls"}'
        tool_use toolu_1 Bash '{"command":"ls"}'
        tool_result toolu_1 'a.txt' false
        say '{"type":"system","subtype":"compact_boundary","compact_metadata":{"trigger":"auto","pre_tokens":9000,"post_tokens":1200}}'
        call_usage
        done_turn
        ;;
    approval)
        init
        ask req-1 Bash
        read_line
        printf '%s\n' "$line" >>"$dir/answers"
        text answered
        done_turn
        ;;
    pending_approval)
        init
        ask req-1 Bash
        read_line
        case "$line" in
        *set_permission_mode*) reply "$(field request_id)"; read_line ;;
        esac
        printf '%s\n' "$line" >>"$dir/answers"
        done_turn
        ;;
    interrupt)
        init
        if [ "$turns" = 1 ]; then
            text working
            while :; do
                read_line
                case "$line" in *'"subtype":"interrupt"'*) break ;; esac
            done
            reply "$(field request_id)"
            say '{"type":"result","subtype":"error_during_execution","is_error":true,"errors":["interrupted"]}'
        else
            text again
            done_turn
        fi
        ;;
    steer)
        init
        text first
        first_uuid=$uuid
        next_user
        # Taken up only after the first answer: the CLI then starts a second one.
        done_turn
        replay
        text second
        done_turn
        ;;
    crash)
        init
        if [ -e "$dir/crashed" ]; then
            text recovered
            done_turn
        else
            touch "$dir/crashed"
            call_usage
            text partial
            echo "fatal: something broke for user@example.test" >&2
            exit 3
        fi
        ;;
    logged_out | expired)
        init
        if [ "$scenario" = logged_out ]; then api='"api_error":"no_credential",'; else api='"api_error_status":401,'; fi
        say '{"type":"assistant","parent_tool_use_id":null,"error":"authentication_failed","message":{"content":[{"type":"text","text":"Please run /login"}]}}'
        say "{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,$api\"result\":\"Please run /login\"}"
        ;;
    limit)
        init
        say "{\"type\":\"rate_limit_event\",\"rate_limit_info\":{\"status\":\"rejected\",\"resetsAt\":$(($(date +%s) + 7500))}}"
        say '{"type":"assistant","parent_tool_use_id":null,"error":"rate_limit","message":{"content":[]}}'
        say '{"type":"result","subtype":"success","is_error":true,"api_error_status":429,"result":"You have hit your limit"}'
        ;;
    hang)
        init
        sleep 60 &
        echo $! >"$dir/grandchild"
        echo $$ >"$dir/child"
        text started
        wait
        ;;
    esac
done
