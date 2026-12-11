-- KEYS[1] is the bucket for one quota and one resolved identity.
-- ARGV: cost, test clock (-1 for Redis TIME), then (algorithm, rate, interval_ms)
-- for each policy in order. Return (allowed, current, remaining, retry_ms) per policy.
local key = KEYS[1]
local cost = tonumber(ARGV[1])
local now = tonumber(ARGV[2])
if now == -1 then
    local time = redis.call('TIME')
    now = tonumber(time[1]) * 1000 + math.floor(tonumber(time[2]) / 1000)
end

local sliding_window = 1
local fixed_window = 2
local token_bucket = 3
local max_policies = 10
local slots_per_policy = 6
local max_units = 1000000
local max_window = 2147483647
local max_ttl = max_window * 2
local max_safe = 9007199254740991
local policy_count = (#ARGV - 2) / 3

local function integer_between(value, first, last)
    return type(value) == 'number' and value >= first and value <= last and value == math.floor(value)
end

if not integer_between(now, 0, max_safe - max_ttl)
    or not integer_between(cost, 1, max_units)
    or not integer_between(policy_count, 1, max_policies) then
    return redis.error_reply('ERR invalid request quota input')
end

-- Each position owns one sliding record, one token record, and four fixed
-- interval records. Keep live fixed intervals separate during config rollout
-- so an older Gateway cannot reset the newer configuration's counter.
-- Each record is
-- {expires_at, count_or_tokens, window_start_or_refill_ts, algorithm_specific}.
-- The last field is the previous count, fixed interval, or fractional refill.
-- The bound permits all 60 records at their largest MessagePack integer widths.
local max_payload = 4096
local packed = redis.call('GETRANGE', key, 0, max_payload)
local state = {}
if #packed == 0 then
    if redis.call('EXISTS', key) ~= 0 then
        return redis.error_reply('ERR invalid empty request quota state')
    end
else
    if #packed > max_payload then
        return redis.error_reply('ERR invalid request quota state size')
    end
    local ok, decoded = pcall(cmsgpack.unpack, packed)
    if not ok or type(decoded) ~= 'table' then
        return redis.error_reply('ERR invalid request quota state')
    end
    for slot, record in pairs(decoded) do
        if not integer_between(slot, 1, max_policies * slots_per_policy)
            or type(record) ~= 'table' or #record ~= 4
            or not integer_between(record[1], 1, max_safe)
            or not integer_between(record[2], 0, max_units)
            or not integer_between(record[3], 0, max_safe)
            or not integer_between(record[4], 0, max_window)
            or ((slot % slots_per_policy == 1) and record[4] > max_units) then
            return redis.error_reply('ERR invalid request quota policy state')
        end
        if record[1] > now then
            state[slot] = {record[1], record[2], record[3], record[4]}
        end
    end
end

local function evaluate_sliding(record, rate, window)
    local elapsed = now % window
    local start = now - elapsed
    local current, previous = 0, 0
    local expires = now + window * 2
    if record then
        current, previous = record[2], record[4]
        if record[3] < start then
            previous = record[3] >= start - window and current or 0
            current = 0
        elseif record[3] > start then
            start = record[3]
            elapsed = math.max(0, now - start)
            expires = math.max(expires, record[1])
        end
    end

    -- Current, cost and rate are integers, so ceiling the weighted count
    -- preserves the admission comparison and avoids floating-point header drift.
    local weighted_previous = math.floor((previous * (window - elapsed) + window - 1) / window)
    local estimated = weighted_previous + current
    if estimated + cost > rate then
        return {0, math.ceil(estimated), 0, window - elapsed}
    end

    current = current + cost
    local charged = weighted_previous + current
    return {1, charged, rate - charged, 0}, {expires, current, start, previous}
end

local function evaluate_fixed(record, rate, window)
    local elapsed = now % window
    local start = now - elapsed
    local current, expires = 0, now + window
    if record and record[4] == window and record[3] >= start then
        -- A Redis clock rollback must not erase an already charged window.
        current, expires, start = record[2], record[1], record[3]
    end
    if current + cost > rate then
        return {0, current, 0, math.min(expires - now, window)}
    end
    return {1, current + cost, rate - current - cost, 0}, {expires, current + cost, start, window}
end

local function fixed_slot(offset, window)
    local free, earliest
    for slot = offset + 3, offset + slots_per_policy do
        local record = state[slot]
        if not record then
            free = free or slot
        elseif record[4] == window then
            return slot
        else
            earliest = math.min(earliest or record[1], record[1])
        end
    end
    -- A fifth concurrent interval waits for one of the charged records to
    -- expire. Evicting a live interval would let a replica reset its budget.
    return free, earliest
end

local function evaluate_token_bucket(record, rate, window)
    local tokens, last_ts, remainder = rate, now, 0
    local expires = now + window * 2
    if record then
        tokens, last_ts, remainder = record[2], record[3], record[4]
    end
    if now >= last_ts then
        local elapsed = now - last_ts
        if elapsed >= window then
            tokens, remainder = rate, 0
        else
            local numerator = elapsed * rate + remainder
            local refill = math.floor(numerator / window)
            tokens = tokens + refill
            remainder = numerator - refill * window
        end
        last_ts = now
    else
        -- Keep the ledger live while the server clock catches up to past work.
        expires = math.max(expires, record[1])
    end
    if tokens >= rate then
        tokens, remainder = rate, 0
    end

    -- Existing buckets retain earned refill even when a sibling policy denies.
    local refilled = record and {expires, tokens, last_ts, remainder} or nil
    if tokens < cost then
        local required = (cost - tokens) * window - remainder
        local retry = math.max(1, math.floor((required - 1) / rate) + 1)
        return {0, tokens, 0, retry}, nil, refilled
    end
    local charged = tokens - cost
    return {1, charged, charged, 0}, {expires, charged, last_ts, remainder}, refilled
end

local evaluate = {evaluate_sliding, evaluate_fixed, evaluate_token_bucket}
local allowed = true
local replies, charges, refills = {}, {}, {}
for policy = 1, policy_count do
    local offset = 3 * (policy - 1)
    local algorithm = tonumber(ARGV[offset + 3])
    local rate = tonumber(ARGV[offset + 4])
    local window = tonumber(ARGV[offset + 5])
    if not integer_between(algorithm, sliding_window, token_bucket)
        or not integer_between(rate, 1, max_units)
        or not integer_between(window, 100, max_window) then
        return redis.error_reply('ERR invalid request quota policy')
    end
    local state_offset = slots_per_policy * (policy - 1)
    local slot, earliest
    if algorithm == fixed_window then
        slot, earliest = fixed_slot(state_offset, window)
    elseif algorithm == sliding_window then
        slot = state_offset + 1
    else
        slot = state_offset + 2
    end
    local result, charged, refilled
    if slot then
        result, charged, refilled = evaluate[algorithm](state[slot], rate, window)
        charges[slot] = charged
        refills[slot] = refilled
    else
        result = {0, 0, 0, earliest - now}
    end
    for _, value in ipairs(result) do
        replies[#replies + 1] = value
    end
    if result[1] == 0 then
        allowed = false
    end
end

local updates = allowed and charges or refills
if next(updates) then
    for slot, record in pairs(updates) do
        state[slot] = record
    end
    local ttl = 0
    for _, record in pairs(state) do
        ttl = math.max(ttl, record[1] - now)
    end
    redis.call('SET', key, cmsgpack.pack(state), 'PX', math.min(ttl, max_ttl))
end

return replies
