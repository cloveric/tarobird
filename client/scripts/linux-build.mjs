import { electronBuildCLI } from './electron-build.mjs';
await electronBuildCLI(process.argv.slice(2), { platform: 'linux', arch: 'x64', production: true });
