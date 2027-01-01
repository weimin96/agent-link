# Installed code, not a remote script. Input is JSON data on stdin. The bridge
# never uses a window caption, keystrokes, pointer events, focus or clipboard.
$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
$WarningPreference = 'SilentlyContinue'
$utf8 = New-Object System.Text.UTF8Encoding($false)
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
$dispatched = $false
function Out-Reply($obj) { [Console]::Out.Write(($obj | ConvertTo-Json -Compress -Depth 6)) }
try {
  if (-not [Environment]::UserInteractive -or -not [Environment]::Is64BitProcess) { throw 'unavailable' }
  $me = [Security.Principal.WindowsIdentity]::GetCurrent()
  $principal = New-Object Security.Principal.WindowsPrincipal($me)
  if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) { throw 'elevated' }
  $null = [Reflection.Assembly]::Load('UIAutomationClient, Version=4.0.0.0, Culture=neutral, PublicKeyToken=31bf3856ad364e35')
  $null = [Reflection.Assembly]::Load('UIAutomationTypes, Version=4.0.0.0, Culture=neutral, PublicKeyToken=31bf3856ad364e35')
  $q = ConvertFrom-Json ([Console]::In.ReadToEnd())
  $sid = [Diagnostics.Process]::GetCurrentProcess().SessionId
  $sys = [Environment]::SystemDirectory
  $pack = [Environment]::GetFolderPath('ProgramFiles') + '\WindowsApps\'
  function Get-App($p) {
    if ($p.SessionId -ne $sid -or $sid -eq 0 -or $p.HasExited -or $p.MainWindowHandle -eq [IntPtr]::Zero) { return }
    $path = [IO.Path]::GetFullPath($p.MainModule.FileName)
    $leaf = [IO.Path]::GetFileName($path)
    # Arbitrary similarly named EXEs never qualify. Require a protected OS
    # location, exact package-family publisher, and a valid Microsoft signer.
    $app = $null
    if ($path -ieq ($sys+'\notepad.exe')) { $app = 'win.notepad' }
    elseif ($path -ieq ($sys+'\mspaint.exe')) { $app = 'win.paint' }
    elseif ($path.StartsWith($pack, [StringComparison]::OrdinalIgnoreCase)) {
      $rel = $path.Substring($pack.Length)
      if ($rel -match '^Microsoft\.WindowsNotepad_[0-9.]+_(x64|arm64)__8wekyb3d8bbwe\\(Notepad\\)?Notepad\.exe$') { $app='win.notepad' }
      elseif ($rel -match '^Microsoft\.WindowsCalculator_[0-9.]+_(x64|arm64)__8wekyb3d8bbwe\\CalculatorApp\.exe$') { $app='win.calculator' }
      elseif ($rel -match '^Microsoft\.Paint_[0-9.]+_(x64|arm64)__8wekyb3d8bbwe\\(PaintApp\\)?mspaint\.exe$') { $app='win.paint' }
    }
    if (!$app) {
      # Only ordinary trusted native applications. Actionability is determined
      # by the exact UIA patterns and the complete window tree below.
      $roots=@([Environment]::GetFolderPath('ProgramFiles'),[Environment]::GetFolderPath('ProgramFilesX86'))
      if (-not ($roots | Where-Object { $_ -and $path.StartsWith(($_+'\'),[StringComparison]::OrdinalIgnoreCase) })) {return}
      if ($path.StartsWith($pack,[StringComparison]::OrdinalIgnoreCase)) {return}
      $base=[IO.Path]::GetFileNameWithoutExtension($leaf)
      if ($base -notmatch '^[a-zA-Z0-9_.+-]{1,56}$' -or $base -match '(?i)pass|cred|auth|login|vault|terminal|shell|console|ssh|putty|browser|chrome|msedge|firefox|devbridge|agentlink|powershell|mstsc|remote.?desktop|keepass|bitwarden|keychain|securecrt|winscp|wezterm|tabby|mintty|vscode|devenv') {return}
      $app='win.structure.'+$base
    }
    # Machine's trusted system/WindowsApps directories only. Refuse redirected
    # components. Packaged exes may be catalog signed, so fall closed if the
    # trusted Authenticode verifier cannot establish signer identity.
    $item = [IO.FileInfo]::new($path)
    while ($null -ne $item) {
      if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) { return }
      if ($item -is [IO.FileInfo]) {$item=$item.Directory} else {$item=$item.Parent}
    }
    $cert = Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath $path
    if ($cert.Status -ne 'Valid' -or !$cert.SignerCertificate -or
        (!$app.StartsWith('win.structure.') -and $cert.SignerCertificate.Subject -notmatch '(?:^|,\s*)O=Microsoft Corporation(?:,|$)')) {return}
    return $app
  }
  function Get-Scope($p) {
    $a=Get-App $p; if (!$a) {return}
    $p.Refresh()
    $h=$p.MainWindowHandle.ToInt64()
    if ($h -le 0 -or $h -gt [int]::MaxValue) {return}
    return @{app=$a;pid=[uint32]$p.Id;started_us=[int64]($p.StartTime.ToUniversalTime().Ticks / 10);window_id=[uint32]$h}
  }
  function Assert-Scope($w) {
    $p=[Diagnostics.Process]::GetProcessById($w.pid)
    $s=Get-Scope $p
    if (!$s -or $s.app -cne $w.app -or $s.pid -ne $w.pid -or $s.started_us -ne $w.started_us -or $s.window_id -ne $w.window_id) {throw 'scope'}
    $e=[Windows.Automation.AutomationElement]::FromHandle([IntPtr]([int]$w.window_id))
    $v=$e.Current
    if ($v.ProcessId -ne $w.pid -or $v.NativeWindowHandle -ne $w.window_id -or $v.IsPassword -or !$v.IsEnabled -or $v.IsOffscreen -or $v.ControlType.ProgrammaticName -ne 'ControlType.Window') {throw 'scope'}
    if ($w.app.StartsWith('win.structure.') -and
        ($v.FrameworkId -notin @('WPF','Win32','WinForm','WinForms','XAML','WinUI') -or $v.ClassName -match '(?i)dialog|popup|terminal|console|credential|chrome_widget')) {throw 'non-ordinary'}
    if ($w.app -eq 'win.notepad' -and $v.ClassName -ne 'Notepad') { throw 'scope' }
    $wp=$e.GetCurrentPattern([Windows.Automation.WindowPattern]::Pattern).Current
    if ($wp.IsModal -or $wp.WindowInteractionState -ne 'ReadyForUserInteraction') {throw 'modal'}
    return $e
  }
  function Test-EmptyRange($r) {
    return $r.CompareEndpoints([Windows.Automation.Text.TextPatternRangeEndpoint]::Start,$r,[Windows.Automation.Text.TextPatternRangeEndpoint]::End) -eq 0
  }
  function Assert-ElementScope($w, $root, $f) {
    for ($i=0;$i -lt 24 -and $null -ne $f;$i++) {
      $v=$f.Current
      if ($v.IsPassword -or $v.ProcessId -ne $w.pid) {throw 'focus'}
      if ([Windows.Automation.Automation]::Compare($f,$root)) {return}
      if ($v.ControlType.ProgrammaticName -eq 'ControlType.Window') {throw 'different'}
      $f=[Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($f)
    }
    throw 'focus'
  }
  function Assert-Foreground($w,$root) { Assert-ElementScope $w $root ([Windows.Automation.AutomationElement]::FocusedElement) }
  # Select() is not a generic click. Only accept a radio-style single-selection
  # native tab strip, never a command/button masquerading as an item. Bind both
  # parent and item at the time of dispatch; no titles or tab contents returned.
  function Get-TabSelection($w,$root,$node) {
    $selection=$null
    if (!$node.TryGetCurrentPattern([Windows.Automation.SelectionItemPattern]::Pattern,[ref]$selection)) {return}
    $container=$selection.Current.SelectionContainer
    if ($null -eq $container) {return}
    Assert-ElementScope $w $root $container
    $pv=$container.Current
    if ($pv.ControlType.ProgrammaticName -ne 'ControlType.Tab' -or $pv.IsOffscreen -or !$pv.IsEnabled) {return}
    $sp=$null
    if (!$container.TryGetCurrentPattern([Windows.Automation.SelectionPattern]::Pattern,[ref]$sp) -or $sp.Current.CanSelectMultiple) {return}
    return $selection
  }
  function Get-PrivateToken($w,$node,$key) {
    $rid=$node.GetRuntimeId() -join '.'
    if (!$w.app.StartsWith('win.structure.')) {return $rid}
    $v=$node.Current
    $parent=[Windows.Automation.TreeWalker]::ControlViewWalker.GetParent($node)
    if ($null -eq $parent) {throw 'stale'}
    # Only local binding evidence. A reused UIA runtime ID or a renamed tab /
    # substitute control isn't sufficient. Never send these properties to peers.
    $name=if ($key -ceq 'empty-document') {''} else {$v.Name}
    if ($name.Length -gt 256 -or $v.AutomationId.Length -gt 256) {throw 'budget'}
    $proof=ConvertTo-Json -InputObject @($w.pid,$w.started_us,$w.window_id,($parent.GetRuntimeId() -join '.'),$v.FrameworkId,$v.ClassName,$v.ControlType.ProgrammaticName,$v.AutomationId,$name) -Compress
    $sha=[Security.Cryptography.SHA256]::Create()
    try {$sum=[BitConverter]::ToString($sha.ComputeHash($utf8.GetBytes($proof))).Replace('-','').ToLowerInvariant()} finally {$sha.Dispose()}
    return $rid+'#'+$sum
  }
  if ($q.mode -ceq 'list') {
    $all=@()
    $inspected=0
    foreach($p in [Diagnostics.Process]::GetProcesses()) {
      try {
        if($all.Count -ge 32 -or $inspected -ge 64){break}
        if($p.SessionId -ne $sid -or $p.MainWindowHandle -eq [IntPtr]::Zero){continue}
        $inspected++
        $s=Get-Scope $p
        if($s){$all+=@($s)}
      } catch {} finally {$p.Dispose()}
    }
    Out-Reply @{ok=$true; windows=$all}; exit 0
  }
  $w=$q.window
  $root=Assert-Scope $w
  if ($q.mode -ceq 'check') { Out-Reply @{ok=$true; confirmed=$true};exit 0 }
  if ($q.mode -cne 'inspect' -and $q.mode -cne 'act' -and $q.mode -cne 'visual' -and $q.mode -cne 'visual_scroll') {throw 'mode'}
  if ($q.mode -in @('act','visual','visual_scroll')) {
    # The owner can click back into their chosen window after approving in
    # AgentLink. Observe focus only; never move it or retry an action.
    $deadline=[DateTime]::UtcNow.AddSeconds(4)
    do {
      try {Assert-Foreground $w $root; break}
      catch {if([DateTime]::UtcNow -ge $deadline){throw 'focus'};Start-Sleep -Milliseconds 100}
    } while ($true)
  }
  $walker=[Windows.Automation.TreeWalker]::ControlViewWalker
  $nodes=[Collections.Generic.Queue[object]]::new()
  $nodes.Enqueue($root)
  $meters=@{}; $duplicateMeters=@{}; $duplicateCommands=@{}; $commands=@{}
  foreach ($cmd in @($q.commands)) {if ($cmd) {$commands[$cmd.id]=$cmd}}
  $fields=@{}; $keyRefs=@{}; $counts=@{}; $seen=0; $tabs=0; $display=$null; $generic=$w.app.StartsWith('win.structure.'); $editors=0; $tabRoots=0; $expanders=0; $singleLineInput=$false; $unknownInput=$false
  while ($nodes.Count -gt 0) {
    $node=$nodes.Dequeue();$v=$node.Current
    if ($v.ProcessId -ne $w.pid -or $v.IsPassword) {throw 'private'}
    $t=$v.ControlType.ProgrammaticName
    # Closed WinUI flyout hosts (e.g. TeachingTip) stay in the tree with IsOffscreen=true;
    # only a visible nested window can present a modal dialog. Offscreen nodes are never bound below.
    if (![Windows.Automation.Automation]::Compare($root,$node) -and $t -eq 'ControlType.Window' -and !$v.IsOffscreen) {throw 'dialog'}
    if ($q.mode -in @('visual','visual_scroll') -and ([string]$v.Name) -match '(?i)password|passcode|credential|authentication|verification code|security prompt|terminal|console|login|sign in|密码|验证码|身份验证|登录|凭据'){throw 'private'}
    if ($v.FrameworkId -in @('Chrome','Edge') -or $v.ClassName -match '(?i)chrome_render|internet explorer_server|webview|terminal|console|credential|password') {throw 'private'}
    if ($t -in @('ControlType.Edit','ControlType.Document')) { $editors++ }
    if ($generic -and $t -eq 'ControlType.Edit') {
      $singleLineInput=$true
      if (!$v.IsOffscreen -and $v.ClassName -notmatch '^(?:Scintilla|RichEdit[0-9a-z]*|RichTextBox)$' -and
          @('Search','Find','Zoom','Zoom level','Page number','查找','搜索','缩放','缩放比例','页码') -notcontains ([string]$v.Name).Trim()) { $unknownInput=$true }
    }
    if ($t -eq 'ControlType.Tab') { $tabRoots++ }
    if (!$v.IsOffscreen -and $v.IsEnabled) {
      $cat=switch ($t) {
        'ControlType.Button' {'buttons'}
        'ControlType.Edit' {'editors'}
        'ControlType.Document' {'editors'}
        'ControlType.TabItem' {'tabs'}
        default {'other-controls'}
      }
      $counts[$cat]=1+[int]$counts[$cat]; if($t -eq 'ControlType.TabItem') {$tabs++}
      $key=$null
      # Optional numeric witness for ordinary buttons: remember only a
      # verified semantic meter in this window. No raw label/value leaves it.
      if ($generic -and $t -in @('ControlType.Slider','ControlType.Spinner') -and $v.AutomationId -and $v.Name) {
        $m=$null
        if ($t -eq 'ControlType.Slider' -and @('Zoom','Zoom level','缩放','缩放比例') -contains $v.Name.Trim()) {$m='zoom'}
        elseif ($t -eq 'ControlType.Spinner' -and @('Page number','页码') -contains $v.Name.Trim()) {$m='page'}
        $range=$null
        if ($m -and $node.TryGetCurrentPattern([Windows.Automation.RangeValuePattern]::Pattern,[ref]$range)) {
          if ($meters.ContainsKey($m)) { $duplicateMeters[$m]=$true } else { $meters[$m]=$node }
        }
      }
      if ($w.app -ceq 'win.calculator' -and $t -eq 'ControlType.Button' -and $v.AutomationId -cmatch '^num([0-9])Button$') {
        $key='digit-'+$Matches[1]
      } elseif ($w.app -ceq 'win.calculator' -and $t -eq 'ControlType.Text' -and $v.AutomationId -ceq 'CalculatorResults') {
        if ($null -ne $display) {throw 'ambiguous'}; $display=$node
      } elseif ($generic -and $t -eq 'ControlType.Button') {
        $expand=$null
        if ($node.TryGetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern,[ref]$expand) -and
            $expand.Current.ExpandCollapseState -in @('Collapsed','Expanded')) {
          $expanders++
          if ($expanders -le 12 -and $expand.Current.ExpandCollapseState -eq 'Collapsed') { $key='expand-section-'+$expanders }
        }
        if (!$key -and $v.AutomationId -and $v.Name -and $v.Name.Length -le 64) {
          $ip=$null
          if ($node.TryGetCurrentPattern([Windows.Automation.InvokePattern]::Pattern,[ref]$ip)) {
            foreach ($cmd in $commands.Values) {
              foreach ($label in $cmd.labels) {
                if ([string]::Equals($v.Name.Trim(),$label,[StringComparison]::OrdinalIgnoreCase)) {$key=$cmd.id; break}
              }
              if ($key) {break}
            }
          }
        }
      } elseif ($generic -and $t -eq 'ControlType.TabItem' -and $tabs -le 12) {
        $sel=Get-TabSelection $w $root $node
        if ($null -ne $sel -and !$sel.Current.IsSelected) { $key='select-tab-'+$tabs }
      } elseif ($generic -and $t -eq 'ControlType.Document' -and $v.FrameworkId -in @('Win32','WinForm','WinForms','WPF') -and
          $v.ClassName -match '^(RichEdit[0-9A-Za-z]*|RichTextBox)$') {
        # A generic single-line Edit/value is not a document. Never touch an
        # existing value, focused shell, arbitrary app setting or password.
        $vp=$null;$tp=$null
        if ($node.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern,[ref]$vp) -and !$vp.Current.IsReadOnly -and
            $node.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern,[ref]$tp) -and (Test-EmptyRange $tp.DocumentRange)) { $key='empty-document' }
      } elseif ($w.app -ceq 'win.notepad' -and $t -in @('ControlType.Edit','ControlType.Document') -and
          $v.ClassName -in @('Edit','RichEditD2DPT','RichEditD2D') -and
          ($v.AutomationId -in @('15','TextEditor','RichEditD2DPT') -or ($v.ClassName -ceq 'RichEditD2DPT' -and [string]::IsNullOrEmpty($v.AutomationId)))) {
        $vp=$null;$tp=$null
        if ($node.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern,[ref]$vp) -and !$vp.Current.IsReadOnly -and
            $node.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern,[ref]$tp) -and (Test-EmptyRange $tp.DocumentRange)) { $key='empty-note' }
      }
      if ($null -ne $key) {
        if ($fields.ContainsKey($key)) {
          if (!$commands.ContainsKey($key)) {throw 'ambiguous'}
          $duplicateCommands[$key]=$true
        }
        $fields[$key]=$node
        $keyRefs[$key]=Get-PrivateToken $w $node $key
      }
    }
    $child=$walker.GetFirstChild($node)
    while ($null -ne $child) {
      if ((++$seen) -gt 240) {throw 'tree budget'}
      $nodes.Enqueue($child); $child=$walker.GetNextSibling($child)
    }
  }
  foreach ($k in $duplicateCommands.Keys) {$fields.Remove($k); $keyRefs.Remove($k)}
  foreach ($k in $duplicateMeters.Keys) {$meters.Remove($k)}
  if ($tabs -gt 1) { $fields.Remove('empty-note'); $keyRefs.Remove('empty-note') }
  if ($tabs -gt 1 -or $editors -ne 1) { $fields.Remove('empty-document'); $keyRefs.Remove('empty-document') }
  if ($tabs -gt 12 -or $tabRoots -ne 1) {
    foreach ($k in @($fields.Keys | Where-Object { $_ -like 'select-tab-*' })) { $fields.Remove($k); $keyRefs.Remove($k) }
  }
  if ($singleLineInput -or $expanders -gt 12) {
    foreach ($k in @($fields.Keys | Where-Object { $_ -like 'expand-section-*' })) { $fields.Remove($k); $keyRefs.Remove($k) }
  }
  if ($singleLineInput) { $fields.Remove('empty-document'); $keyRefs.Remove('empty-document') }
  if ($generic -and $unknownInput) { $fields.Clear(); $keyRefs.Clear() }
  if (!$display -and $w.app -ceq 'win.calculator') {$fields.Clear();$keyRefs.Clear()}
  if ($q.mode -ceq 'visual_scroll') {
    # Coordinates come only from the local provider's fresh exact frame.
    function No-Scroll($status='unsupported') {
      if ($script:dispatched) {throw 'unconfirmed'}
      Out-Reply @{ok=$true;confirmed=$false;scroll_status=$status};exit 0
    }
    if ($unknownInput) {throw 'unclassified input'}
    if ($q.direction -notin @('up','down','left','right') -or $q.lines -lt 1 -or $q.lines -gt 12) {throw 'input'}
    $horizontal=$q.direction -in @('left','right')
    $sign=if ($q.direction -in @('down','right')) {1} else {-1}
    $point=[System.Windows.Point]::new([double]$q.screen_point.x,[double]$q.screen_point.y)
    $bounds=$q.captured_bounds;$priorRect=$q.ui_bounds
    $again=Assert-Scope $w
    Assert-Foreground $w $again
    $r=$again.Current.BoundingRectangle
    # Exact unchanged native root; the DWM crop excludes invisible borders.
    $crop=[System.Windows.Rect]::new([double]$bounds.x,[double]$bounds.y,[double]$bounds.width,[double]$bounds.height)
    if ($r.X -ne $priorRect.x -or $r.Y -ne $priorRect.y -or $r.Width -ne $priorRect.width -or $r.Height -ne $priorRect.height -or !$r.Contains($crop) -or !$crop.Contains($point)) {
      No-Scroll
    }
    $hit=[Windows.Automation.AutomationElement]::FromPoint($point)
    Assert-ElementScope $w $again $hit
    $scroll=$null; $range=$null; $text=$null; $target=$null; $document=$null; $bar=$null
    $barId=if($horizontal) {'NonClientHorizontalScrollBar'} else {'NonClientVerticalScrollBar'}
    for ($n=$hit;$null -ne $n;) {
      Assert-ElementScope $w $again $n
      $v=$n.Current
      if ($v.IsOffscreen -or !$v.IsEnabled) {throw 'private'}
      $t=$v.ControlType.ProgrammaticName
      if ($null -eq $document -and $t -in @('ControlType.Document','ControlType.Edit')) {$document=$n}
      if ($t -eq 'ControlType.ScrollBar' -and $v.AutomationId -ceq $barId) {$bar=$n}
      $p=$null
      if ($n.TryGetCurrentPattern([Windows.Automation.ScrollPattern]::Pattern,[ref]$p)) {
        $s=$p.Current
        if (($horizontal -and $s.HorizontallyScrollable) -or (!$horizontal -and $s.VerticallyScrollable)) {$scroll=$p;$target=$n;break}
      }
      if ([Windows.Automation.Automation]::Compare($n,$again)) {break}
      $n=$walker.GetParent($n)
    }
    if (!$scroll -and !$bar -and $document) {
      # Search only the hit document.
      $scrollbars=@();$qnodes=[Collections.Generic.Queue[object]]::new();$qnodes.Enqueue($document);$visits=0
      while ($qnodes.Count -gt 0) {
        $item=$qnodes.Dequeue()
        Assert-ElementScope $w $again $item
        if ((++$visits) -gt 160) {throw 'tree budget'}
        $v=$item.Current
        if ($v.ControlType.ProgrammaticName -eq 'ControlType.ScrollBar' -and $v.AutomationId -ceq $barId -and !$v.IsOffscreen -and $v.IsEnabled) {$scrollbars+=@($item)}
        $child=$walker.GetFirstChild($item)
        while ($null -ne $child) {$qnodes.Enqueue($child);$child=$walker.GetNextSibling($child)}
      }
      if ($scrollbars.Count -eq 1) {$bar=$scrollbars[0]}
    }
    if (!$scroll -and $bar) {
      Assert-ElementScope $w $again $bar
      $p=$null
      if ($bar.TryGetCurrentPattern([Windows.Automation.RangeValuePattern]::Pattern,[ref]$p) -and !$p.Current.IsReadOnly) {$range=$p;$target=$bar}
    }
    # Vertical-only focused Document fallback; no text/selection reads.
    if (!$target -and !$horizontal -and $document -and $document.Current.ControlType.ProgrammaticName -eq 'ControlType.Document' -and
        [Windows.Automation.Automation]::Compare($document,[Windows.Automation.AutomationElement]::FocusedElement)) {
      if ($document.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern,[ref]$text)) {$target=$document}
    }
    if (!$target) {No-Scroll}
    $nativeId=Get-PrivateToken $w $target 'native-scroll'
    # Check exact target/geometry before mutation and on readback.
    function Assert-ScrollTarget {
      Assert-Foreground $w $again
      Assert-ElementScope $w $again $target
      $rect=$again.Current.BoundingRectangle
      if ($rect.X -ne $priorRect.x -or $rect.Y -ne $priorRect.y -or $rect.Width -ne $priorRect.width -or $rect.Height -ne $priorRect.height -or !$rect.Contains($crop) -or
          (Get-PrivateToken $w $target 'native-scroll') -cne $nativeId -or $target.Current.IsOffscreen -or !$target.Current.IsEnabled) {throw 'scope'}
    }
    function Invoke-TextScroll {
      Assert-ScrollTarget
      $before=@($text.GetVisibleRanges())
      if ($before.Count -ne 1 -or (Test-EmptyRange $before[0])) {No-Scroll}
      $prior=$before[0]
      $start=[Windows.Automation.Text.TextPatternRangeEndpoint]::Start
      $end=[Windows.Automation.Text.TextPatternRangeEndpoint]::End
      $anchor=$prior.Clone()
      $edge=if($sign -gt 0){$start}else{$end}
      $other=if($sign -gt 0){$end}else{$start}
      $anchor.MoveEndpointByRange($other,$prior,$edge)
      $line=[Windows.Automation.Text.TextUnit]::Line
      if ($anchor.Move($line,$sign*[int]$q.lines) -ne $sign*[int]$q.lines) {No-Scroll}
      # UIA may substitute larger units. Require one visible interior line.
      if ($sign -lt 0) {
        if ($anchor.MoveEndpointByUnit($start,[Windows.Automation.Text.TextUnit]::Character,-1) -ne -1) {No-Scroll}
      }
      $anchor.ExpandToEnclosingUnit($line)
      $rects=@($anchor.GetBoundingRectangles())
      if ($anchor.CompareEndpoints($start,$prior,$start) -le 0 -or $anchor.CompareEndpoints($end,$prior,$end) -ge 0 -or
          $rects.Count -ne 1 -or $rects[0].IsEmpty -or $rects[0].Height -le 0 -or $rects[0].Width -le 0 -or
          !$crop.Contains($rects[0]) -or !$target.Current.BoundingRectangle.Contains($rects[0])) {No-Scroll}
      function Assert-TextFocus {
        Assert-ScrollTarget
        if (![Windows.Automation.Automation]::Compare($target,[Windows.Automation.AutomationElement]::FocusedElement)) {throw 'focus'}
      }
      if (![Windows.Automation.Automation]::Compare((Assert-Scope $w),$again)) {throw 'scope'}
      $fresh=@($text.GetVisibleRanges())
      if ($fresh.Count -ne 1 -or !$fresh[0].Compare($prior) -or
          ![Windows.Automation.Automation]::Compare($hit,[Windows.Automation.AutomationElement]::FromPoint($point))) {throw 'stale'}
      Assert-TextFocus
      $script:dispatched=$true
      $anchor.ScrollIntoView($sign -gt 0)
      $until=[datetime]::UtcNow.AddMilliseconds(700)
      do {
        Assert-TextFocus
        $next=@($text.GetVisibleRanges())
        if ($next.Count -eq 1 -and !(Test-EmptyRange $next[0])) {
          $ds=$next[0].CompareEndpoints($start,$prior,$start)*$sign
          $de=$next[0].CompareEndpoints($end,$prior,$end)*$sign
          if ($ds -ge 0 -and $de -ge 0 -and (($sign -gt 0 -and $ds -gt 0) -or ($sign -lt 0 -and $de -gt 0)) -and
              $next[0].CompareEndpoints($start,$anchor,$start) -le 0 -and $next[0].CompareEndpoints($end,$anchor,$end) -ge 0) {return}
        }
        if ([datetime]::UtcNow -ge $until) {throw 'unconfirmed'}
        Start-Sleep -Milliseconds 35
      } while ($true)
    }
    if ($scroll) {
      $amount=if ($sign -gt 0) {[Windows.Automation.ScrollAmount]::SmallIncrement} else {[Windows.Automation.ScrollAmount]::SmallDecrement}
      $none=[Windows.Automation.ScrollAmount]::NoAmount
      $axisValue={if ($horizontal) {$scroll.Current.HorizontalScrollPercent} else {$scroll.Current.VerticalScrollPercent}}
      for ($step=0;$step -lt [int]$q.lines;$step++) {
        Assert-ScrollTarget
        $prior=& $axisValue
        if ([double]::IsNaN($prior) -or $prior -lt 0 -or $prior -gt 100) {throw 'readback'}
        if (($sign -gt 0 -and $prior -ge 100) -or ($sign -lt 0 -and $prior -le 0)) {
          if (!$dispatched) {No-Scroll 'edge'}
          break
        }
        $dispatched=$true
        if ($horizontal) {$scroll.Scroll($amount,$none)} else {$scroll.Scroll($none,$amount)}
        $until=[datetime]::UtcNow.AddMilliseconds(350)
        do {
          Assert-ScrollTarget
          $now=& $axisValue
          if (![double]::IsNaN($now) -and $now -ge 0 -and $now -le 100 -and ($now-$prior)*$sign -gt 0) {break}
          if ([datetime]::UtcNow -ge $until) {throw 'unconfirmed'}
          Start-Sleep -Milliseconds 35
        } while ($true)
      }
    } elseif ($text) {
      Invoke-TextScroll
    } else {
      Assert-ScrollTarget
      $s=$range.Current
      # Exact non-client range; mutate once then read back.
      $min=$s.Minimum;$max=$s.Maximum;$small=$s.SmallChange;$prior=$s.Value
      foreach ($num in @($min,$max,$small,$prior)) {if ([double]::IsNaN($num) -or [double]::IsInfinity($num)) {throw 'range'}}
      if ($small -le 0 -or $max -le $min -or $prior -lt $min -or $prior -gt $max) {
        No-Scroll
      }
      $wanted=[math]::Min($max,[math]::Max($min,$prior+$sign*$small*[int]$q.lines))
      if ($wanted -eq $prior) {No-Scroll 'edge'}
      $dispatched=$true
      $range.SetValue($wanted)
      $until=[datetime]::UtcNow.AddMilliseconds(700)
      do {
        Assert-ScrollTarget
        $now=$range.Current.Value
        if (($now-$prior)*$sign -gt 0 -and [math]::Abs($now-$wanted) -le 0.000001) {break}
        if ([datetime]::UtcNow -ge $until) {throw 'unconfirmed'}
        Start-Sleep -Milliseconds 35
      } while ($true)
    }
    $final=Assert-Scope $w
    if (![Windows.Automation.Automation]::Compare($final,$again)) {throw 'unconfirmed'}
    Assert-ScrollTarget
    if (!$dispatched) {throw 'unconfirmed'}
    Out-Reply @{ok=$true;confirmed=$true;scroll_status='verified'};exit 0
  }
  if ($q.mode -ceq 'visual') {
    if ($unknownInput) {throw 'unclassified input'}
    $again=Assert-Scope $w
    Assert-Foreground $w $again
    if ($q.input_type -in @('type_text','press_key')) {
      $f=[Windows.Automation.AutomationElement]::FocusedElement;$v=$f.Current
      if ($v.IsPassword -or $v.IsOffscreen -or !$v.IsEnabled) {throw 'focus'}
      if ($q.input_type -eq 'type_text') {
        if ($v.ControlType.ProgrammaticName -notin @('ControlType.Document','ControlType.Edit') -or $v.ClassName -notmatch '^(RichEdit[0-9a-z]*|RichTextBox|Edit)$') {throw 'focus'}
        $vp=$null;$tp=$null
        if (!$f.TryGetCurrentPattern([Windows.Automation.TextPattern]::Pattern,[ref]$tp) -or !$f.TryGetCurrentPattern([Windows.Automation.ValuePattern]::Pattern,[ref]$vp) -or $vp.Current.IsReadOnly) {throw 'focus'}
        if ($v.ControlType.ProgrammaticName -eq 'ControlType.Edit' -and $w.app -ne 'win.notepad') {throw 'focus'}
      }
    }
    $r=$again.Current.BoundingRectangle
    if ($r.IsEmpty -or $r.Width -le 0 -or $r.Height -le 0) {throw 'scope'}
    Out-Reply @{ok=$true;confirmed=$true;ui_bounds=@{x=$r.X;y=$r.Y;width=$r.Width;height=$r.Height}};exit 0
  }
  if ($q.mode -ceq 'inspect') {
    $items=@()
    foreach ($k in $fields.Keys) {$items+=@(@{name=$k;token=$keyRefs[$k]})}
    $summary=@();foreach($k in $counts.Keys){$summary+=@('readonly-'+$k+'-'+$counts[$k])}
    Out-Reply @{ok=$true;refs=$items;summary=$summary};exit 0
  }
  $key=[string]$q.name
  if (!$fields.ContainsKey($key) -or $keyRefs[$key] -cne $q.token) {throw 'stale'}
  $node=$fields[$key]
  $again=Assert-Scope $w
  Assert-Foreground $w $again
  Assert-ElementScope $w $again $node
  if ((Get-PrivateToken $w $node $key) -cne $q.token) {throw 'stale'}
  if (![Windows.Automation.Automation]::Compare($root,$again) -or $node.Current.IsPassword -or !$node.Current.IsEnabled -or $node.Current.IsOffscreen) {throw 'stale'}
  if (($key -ceq 'empty-note' -or $key -ceq 'empty-document') -and $q.action -ceq 'fill') {
    $txt=[string]$q.text
    if (!$txt -or $utf8.GetByteCount($txt) -gt 512 -or $txt -match '[\p{Cc}\u2028-\u202E\u2066-\u2069]') {throw 'input'}
    $vp=$node.GetCurrentPattern([Windows.Automation.ValuePattern]::Pattern)
    $tp=$node.GetCurrentPattern([Windows.Automation.TextPattern]::Pattern)
    if ($vp.Current.IsReadOnly -or !(Test-EmptyRange $tp.DocumentRange)) {throw 'not blank'}
    $dispatched=$true
    $vp.SetValue($txt)
    if ($tp.DocumentRange.GetText($txt.Length+1) -cne $txt) {throw 'unconfirmed'}
  } elseif ($generic -and $commands.ContainsKey($key) -and $q.action -ceq 'press') {
    $cmd=$commands[$key]; $meter=$meters[$cmd.meter]; $prior=$null; $priorToken=$null; $range=$null
    if ($meter) {
      Assert-ElementScope $w $again $meter
      $priorToken=Get-PrivateToken $w $meter 'meter'
      $range=$meter.GetCurrentPattern([Windows.Automation.RangeValuePattern]::Pattern)
      $prior=$range.Current.Value
    }
    $ip=$node.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern)
    $dispatched=$true
    $ip.Invoke()
    # Invoke returns after dispatch; an unobservable effect is NOT success.
    if ($null -eq $prior -or [double]::IsNaN($prior) -or $prior -lt 0 -or $prior -gt 1000000) {throw 'unconfirmed'}
    $until=[datetime]::UtcNow.AddMilliseconds(850)
    do {
      $now=$range.Current.Value
      $delta=($now-$prior)*$cmd.direction
      if (![double]::IsNaN($now) -and $now -ge 0 -and $now -le 1000000 -and
          (($cmd.meter -eq 'zoom' -and $delta -gt 0) -or ($cmd.meter -eq 'page' -and $prior -eq [math]::Truncate($prior) -and $delta -eq 1))) {break}
      if ([datetime]::UtcNow -ge $until) {throw 'unconfirmed'}
      Start-Sleep -Milliseconds 40
    } while ($true)
    Assert-ElementScope $w $again $meter
    if ((Get-PrivateToken $w $meter 'meter') -cne $priorToken -or $meter.Current.IsOffscreen) {throw 'unconfirmed'}
  } elseif ($generic -and $key -cmatch '^expand-section-(?:[1-9]|1[0-2])$' -and $q.action -ceq 'press') {
    $expand=$node.GetCurrentPattern([Windows.Automation.ExpandCollapsePattern]::Pattern)
    if ($expand.Current.ExpandCollapseState -ne 'Collapsed') {throw 'stale'}
    $dispatched=$true; $expand.Expand()
    if ($expand.Current.ExpandCollapseState -ne 'Expanded') {throw 'unconfirmed'}
  } elseif ($generic -and $key -cmatch '^select-tab-(?:[1-9]|1[0-2])$' -and $q.action -ceq 'press') {
    $sel=Get-TabSelection $w $again $node
    if ($null -eq $sel -or $sel.Current.IsSelected) {throw 'stale'}
    $dispatched=$true
    $sel.Select()
    if (!$sel.Current.IsSelected) {throw 'unconfirmed'}
  } elseif ($key -cmatch '^digit-[0-9]$' -and $q.action -ceq 'press') {
    $before=$display.Current.Name
    $ip=$node.GetCurrentPattern([Windows.Automation.InvokePattern]::Pattern)
    $dispatched=$true; $ip.Invoke()
    # Read back only the known local calculator display; do NOT repeat Invoke.
    $t=[DateTime]::UtcNow.AddMilliseconds(950)
    do {
      $now=$display.Current.Name
      if ($now -and $now -cne $before) {break}
      if ([DateTime]::UtcNow -ge $t) {throw 'unconfirmed'}
      Start-Sleep -Milliseconds 40
    } while ($true)
  } else {throw 'operation'}
  $after=Assert-Scope $w
  if (![Windows.Automation.Automation]::Compare($root,$after)){throw 'unconfirmed'}
  Assert-Foreground $w $after
  Assert-ElementScope $w $after $node
  if ((Get-PrivateToken $w $node $key) -cne $q.token) {throw 'unconfirmed'}
  Out-Reply @{ok=$true;confirmed=$true}
} catch {
  # Never print COM/PowerShell exception text (it may contain document values).
  Out-Reply @{ok=$false;uncertain=$dispatched};exit 1
}
