# The front of a zkm-gpu-server run by zkm-fleet: perl gpu-front.pl PORT SERVER_PORT.
# Listens on PORT: answers GET /healthz (200 while the GPU server accepts
# connections) and passes every other connection through to it.
use strict; use IO::Socket::INET; use Socket;
my ($port, $back) = @ARGV;
$SIG{CHLD} = 'IGNORE'; $SIG{PIPE} = 'IGNORE';
my $l = IO::Socket::INET->new(LocalAddr => '0.0.0.0', LocalPort => $port, Listen => 128, ReuseAddr => 1) or die "listen: $!";
sub put { my ($s, $d) = @_; my $o = 0; while ($o < length $d) { my $n = syswrite($s, $d, length($d) - $o, $o); return 0 unless defined $n; $o += $n } 1 }
sub pump { my ($a, $b) = @_; my $d; while (sysread($a, $d, 1 << 18)) { put($b, $d) or last } shutdown($b, 1) }
while (1) {
  my $c = $l->accept or next;
  my $pid = fork; if ($pid) { close $c; next }
  close $l; $SIG{CHLD} = 'DEFAULT';
  my $head = ''; my $d;
  while (length $head < 12) { sysread($c, $d, 65536) or exit; $head .= $d }
  my $s = IO::Socket::INET->new(PeerAddr => '127.0.0.1', PeerPort => $back, Timeout => 3);
  if ($head =~ m{^GET /healthz}) { my ($t, $b) = $s ? ('200 OK', 'ok') : ('503 Service Unavailable', 'no'); put($c, "HTTP/1.1 $t\r\nContent-Length: 2\r\nConnection: close\r\n\r\n$b"); exit }
  $s or exit; put($s, $head) or exit;
  my $k = fork; if (!$k) { pump($s, $c); exit }
  pump($c, $s); waitpid $k, 0; exit;
}
