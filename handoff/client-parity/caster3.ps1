$q = "$HOME\.openark\perf-loop\renderdoc\RenderDoc_1.47_64\qrenderdoc.exe"
$p = Start-Process -FilePath $q -ArgumentList '--python', "$HOME\.cache\oa-pass\caster3.py" -WindowStyle Hidden -PassThru
if (-not $p.WaitForExit(240000)) { $p.Kill(); 'timed out' }
