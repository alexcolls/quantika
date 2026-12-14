// quantika.trade/install.sh: the repo's install.sh, as it is.
import { read } from '../lib/facts.ts';

export const GET = () => new Response(read('install.sh'), { headers: { 'content-type': 'text/x-shellscript; charset=utf-8' } });
