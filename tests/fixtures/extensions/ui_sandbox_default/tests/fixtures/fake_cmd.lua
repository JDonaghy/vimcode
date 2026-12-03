-- Fake command stub: a real, standalone Lua script run by `vimcode
-- --run-lua-stub` (see `t.stub_command` in src/test_extension.rs), never
-- loaded by the extension itself. Exits immediately so a spawn that
-- reaches the real OS (because the sandbox allowed it) succeeds fast.
os.exit(0)
