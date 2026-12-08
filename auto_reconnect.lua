-- ============================================================================
-- Anime Adventures In-Game Auto-Reconnect Companion
-- Works standalone in Executor Auto-Execute alongside Windows Watchdog
-- ============================================================================
local PLACE_ID = 8304191830 -- Anime Adventures Lobby
local RETRY_INTERVAL = 6

local env = (type(getgenv) == "function" and getgenv()) or _G
if env.RobloxAutoRejoinLoaded then
    return
end
env.RobloxAutoRejoinLoaded = true

local Players = game:GetService("Players")
local GuiService = game:GetService("GuiService")
local TeleportService = game:GetService("TeleportService")
local CoreGui = game:GetService("CoreGui")

local reconnecting = false

local function startReconnectLoop(reason)
    if reconnecting then
        return
    end
    reconnecting = true
    warn("[AutoReconnect] Triggered (" .. tostring(reason) .. ") -> Teleporting to PlaceId " .. tostring(PLACE_ID))

    task.spawn(function()
        while reconnecting do
            local lp = Players.LocalPlayer
            if lp then
                pcall(function()
                    TeleportService:Teleport(PLACE_ID, lp)
                end)
            end
            task.wait(RETRY_INTERVAL)
        end
    end)
end

-- Hook CoreGui RobloxPromptGui ErrorPrompt
task.spawn(function()
    local promptGui = CoreGui:WaitForChild("RobloxPromptGui", 30)
    local overlay = promptGui and promptGui:WaitForChild("promptOverlay", 30)
    if overlay then
        if overlay:FindFirstChild("ErrorPrompt") then
            startReconnectLoop("Existing ErrorPrompt")
        end
        overlay.ChildAdded:Connect(function(child)
            if child.Name == "ErrorPrompt" then
                startReconnectLoop("ErrorPrompt appeared")
            end
        end)
    end
end)

-- Hook GuiService ErrorMessageChanged
pcall(function()
    GuiService.ErrorMessageChanged:Connect(function(msg)
        if type(msg) == "string" and msg ~= "" then
            startReconnectLoop("ErrorMessageChanged: " .. msg)
        end
    end)
end)

-- Retry cleanly if TeleportService itself fails during reconnect
pcall(function()
    TeleportService.TeleportInitFailed:Connect(function(_player, _result, errMsg)
        warn("[AutoReconnect] TeleportInitFailed: " .. tostring(errMsg))
        task.delay(5, function()
            local lp = Players.LocalPlayer
            if reconnecting and lp then
                pcall(function()
                    TeleportService:Teleport(PLACE_ID, lp)
                end)
            end
        end)
    end)
end)
