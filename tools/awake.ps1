# Keeps the display awake during a measurement. Ends by itself, changes no settings.
param([int]$Seconds = 60)
$api = Add-Type -Name Awake -Namespace Tools -PassThru -MemberDefinition '
[DllImport("kernel32")] public static extern uint SetThreadExecutionState(uint flags);
[DllImport("user32")] public static extern void mouse_event(uint f, int x, int y, uint d, UIntPtr e);'
[void]$api::SetThreadExecutionState([uint32]"0x80000003")
# One pixel back and forth wakes a sleeping monitor.
$api::mouse_event(1, 1, 0, 0, [UIntPtr]::Zero); $api::mouse_event(1, -1, 0, 0, [UIntPtr]::Zero)
Start-Sleep -Seconds $Seconds
[void]$api::SetThreadExecutionState([uint32]"0x80000000")
