param([string]$Tag)

$ErrorActionPreference = 'Stop'
$metadata = cargo metadata --locked --no-deps --format-version 1 | ConvertFrom-Json
if ($LASTEXITCODE -ne 0) { throw 'Cannot read Cargo metadata' }
$version = ($metadata.packages | Where-Object name -eq 'auresnap').version
if (!$version) { throw 'Missing auresnap version' }
if ($Tag -and $Tag -cne "v$version") { throw "Tag $Tag does not match v$version" }

$sections = (Get-Content CHANGELOG.md -Raw -Encoding UTF8) -split '(?m)^##[ \t]+'
$entries = @($sections | Where-Object { ($_ -split '\r?\n', 2)[0].Trim() -ceq "v$version" })
if ($entries.Count -ne 1) { throw "Expected one changelog entry for v$version" }
$items = @($entries[0] -split '\r?\n' | Select-Object -Skip 1 | Where-Object { $_.Trim() })
if (!$items.Count) { throw "Empty changelog for v$version" }
foreach ($item in $items) {
    if ($item -notmatch '^- .*[\u4e00-\u9fff]') { throw "Expected Chinese bullet: $item" }
}
"### 更新内容`n`n" + ($items -join "`n")
